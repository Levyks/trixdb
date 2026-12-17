//! Parser-free prepared statement handles, validity proofs and statement refs.

use std::ops::Deref;
use std::sync::Arc;

use trixdb_catalog::CatalogState;
use trixdb_core::DbError;
use trixdb_ir::{BindKey, ObjectKind, ObjectVersion, Validity};

use crate::engine::{Engine, EngineInnerToken};
use crate::cursor::BatchFailure;
use crate::result::{BindKind, Description, ParameterMeta, ResultColumn, StatementKind};

pub use trixdb_compiler_port::BindLayout;

/// Parser-aware artifacts a compiled prepared handle carries beside its
/// parser-free identity, validity and metadata. Engine code never inspects
/// them.
pub trait PreparedArtifacts: Send + Sync + std::fmt::Debug {
    /// Plan-specific retained bytes beyond the common handle metadata.
    fn retained_bytes(&self) -> usize;
}

/// Shared prepared handle state. `T` is the frontend-owned compiled artifact.
pub struct PreparedInner<T> {
    pub sql: String,
    pub program: Option<Arc<trixdb_compiler_port::Program>>,
    pub layout: BindLayout,
    pub engine: Arc<EngineInnerToken>,
    pub validity: Validity,
    pub description: Description,
    pub artifacts: T,
}

impl<T> Deref for PreparedInner<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.artifacts
    }
}

/// A prepared statement handle. Cheap to clone; clones share the compiled
/// artifact. Independent of any text cache eviction.
pub struct Prepared<T> {
    pub inner: Arc<PreparedInner<T>>,
}

impl<T> Clone for Prepared<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T: PreparedArtifacts> Prepared<T> {
    pub fn new(inner: PreparedInner<T>) -> Self {
        Self {
            inner: Arc::new(inner),
        }
    }

    pub fn describe(&self) -> &Description {
        &self.inner.description
    }

    /// Estimated heap bytes this handle keeps alive, for registries that
    /// bound what one connection may retain (G05.C): its text, compiled
    /// artifacts, validity proof and description. Every input is fixed at
    /// prepare, so a handle always costs the same.
    pub fn retained_bytes(&self) -> usize {
        let common = &self.inner;
        const PER_TEXT_BYTE: usize = 16;
        let columns: usize = common
            .description
            .columns
            .iter()
            .map(|column| column.meta.name.len() + 128)
            .sum();
        let program = common
            .program
            .as_ref()
            .map_or(0, |program| program.retained_bytes);
        common
            .sql
            .len()
            .saturating_mul(PER_TEXT_BYTE)
            .saturating_add(1024)
            .saturating_add(program)
            .saturating_add(columns)
            .saturating_add(common.description.parameters.len() * 64)
            .saturating_add(common.artifacts.retained_bytes())
    }

    /// The compiler's immutable lexical bind layout this handle was compiled
    /// against. Validation and metadata both derive from this one layout.
    pub fn bind_layout(&self) -> &BindLayout {
        &self.inner.layout
    }

    /// Build a prepared handle from a compiler-port owned program. Identity,
    /// metadata, bind layout and output description all derive from the
    /// compiled program; the frontend contributes only its opaque artifacts.
    pub fn from_program(
        engine: &Engine,
        sql: String,
        program: Arc<trixdb_compiler_port::Program>,
        artifacts: T,
    ) -> Self {
        let mut parameters: Vec<ParameterMeta> = (0..program.layout.arity)
            .map(|position| ParameterMeta {
                position,
                data_type: program
                    .parameter_types
                    .get(position)
                    .and_then(Clone::clone)
                    .or_else(|| program.layout.declared_type(position).cloned()),
                kind: BindKind::Positional,
                occurrences: 0,
            })
            .collect();
        for occurrence in &program.layout.occurrences {
            let Some(meta) = parameters.get_mut(occurrence.slot as usize) else {
                continue;
            };
            meta.occurrences += 1;
            if meta.occurrences == 1 {
                meta.kind = match &occurrence.label {
                    trixdb_compiler_port::BindLabel::Numbered(position) => {
                        BindKind::Numbered {
                            position: *position,
                        }
                    }
                    trixdb_compiler_port::BindLabel::Named { spelling, quoted } => {
                        BindKind::Named {
                            name: spelling.clone(),
                            quoted: *quoted,
                        }
                    }
                    trixdb_compiler_port::BindLabel::Anonymous => BindKind::Positional,
                };
            }
        }
        let columns = program
            .output
            .iter()
            .cloned()
            .map(|meta| ResultColumn { meta })
            .collect::<Vec<_>>();
        let kind = match &program.command {
            trixdb_compiler_port::Command::Query(_) => StatementKind::Query,
            trixdb_compiler_port::Command::Analyze(_) => StatementKind::Command,
            trixdb_compiler_port::Command::Truncate(_) => StatementKind::Mutation,
            trixdb_compiler_port::Command::CreateSequence(_) => StatementKind::Command,
        };
        let validity = program.validity.clone();
        let layout = program.layout.clone();
        Self::new(PreparedInner {
            sql,
            program: Some(program),
            layout,
            engine: Arc::clone(&engine.inner),
            validity,
            description: Description {
                parameters,
                columns,
                kind,
            },
            artifacts,
        })
    }

    /// Validate an argument count against the handle's compiler bind layout.
    pub fn validate_arguments(&self, supplied: usize) -> Result<(), DbError> {
        self.inner.description.validate_arity(supplied)
    }

    /// Validate the mutation batch shape before any row executes: the handle
    /// must be one mutation without RETURNING and every supplied row must
    /// match the exact bind arity and finite-FLOAT domain.
    pub fn validate_batch_rows(&self, rows: &[Vec<trixdb_core::Value>]) -> Result<(), BatchFailure> {
        if !matches!(self.inner.description.kind, StatementKind::Mutation) {
            return Err(BatchFailure::new(
                0,
                DbError::Unsupported(
                    "execute_many supports one mutation without RETURNING".into(),
                ),
            ));
        }
        let arity = self.inner.layout.arity;
        for (index, args) in rows.iter().enumerate() {
            validate_bind_arguments(arity, args)
                .map_err(|error| BatchFailure::new(index, error))?;
        }
        Ok(())
    }

    /// Refuse a handle belonging to another engine or compiled under a
    /// different binding context.
    pub fn validate_identity(&self, engine: &Engine, bind: &BindKey) -> Result<(), DbError> {
        if !Arc::ptr_eq(&self.inner.engine, &engine.inner)
            || self.inner.validity.engine_id != engine.inner.engine_id
        {
            return Err(DbError::WrongEngine(
                "prepared statement belongs to a different engine; forked template children and other databases must prepare their own handles".into(),
            ));
        }
        if !self.inner.validity.bind.same_context(bind) {
            return Err(DbError::StaleStatement(
                trixdb_core::StaleReason::ContextChanged,
            ));
        }
        Ok(())
    }

    /// Stale-handle error for a validity proof that no longer matches `cut`.
    pub fn stale_validity_error(
        &self,
        bind: &BindKey,
        engine_id: u64,
        cut: &CatalogState,
    ) -> Option<DbError> {
        let validity = &self.inner.validity;
        let matches = validity.matches_with_objects(
            engine_id,
            bind,
            cut.generation(),
            |object| object_version_matches(object, cut),
        );
        if matches {
            return None;
        }
        if !validity.bind.same_context(bind) {
            Some(DbError::StaleStatement(
                trixdb_core::StaleReason::ContextChanged,
            ))
        } else {
            Some(DbError::StaleStatement(
                trixdb_core::StaleReason::CatalogChanged {
                    compiled: validity.catalog_generation,
                    pinned: cut.generation(),
                },
            ))
        }
    }

    /// Whether the catalog the handle was compiled against still matches the
    /// pinned cut and every recorded object dependency still matches.
    pub fn validate_cut(
        &self,
        bind: &BindKey,
        engine_id: u64,
        cut: &CatalogState,
    ) -> Result<(), DbError> {
        match self.stale_validity_error(bind, engine_id, cut) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for PreparedInner<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedInner")
            .field("sql", &self.sql)
            .field("validity", &self.validity)
            .field("description", &self.description)
            .finish_non_exhaustive()
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for Prepared<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prepared").field("inner", &self.inner).finish()
    }
}

/// Statement reference accepting either raw SQL text or a [`Prepared`] handle.
#[derive(Debug, Clone, Copy)]
pub enum StatementRef<'a, T> {
    Sql(&'a str),
    Prepared(&'a Prepared<T>),
}

impl<'a, T> From<&'a str> for StatementRef<'a, T> {
    fn from(sql: &'a str) -> Self {
        Self::Sql(sql)
    }
}

impl<'a, T> From<&'a String> for StatementRef<'a, T> {
    fn from(sql: &'a String) -> Self {
        Self::Sql(sql.as_str())
    }
}

impl<'a, T> From<&'a Prepared<T>> for StatementRef<'a, T> {
    fn from(prepared: &'a Prepared<T>) -> Self {
        Self::Prepared(prepared)
    }
}

/// Validate an exact bind vector against a statement arity, including the
/// engine's finite-FLOAT bind domain.
pub fn validate_bind_arguments(arity: usize, binds: &[trixdb_core::Value]) -> Result<(), DbError> {
    if binds.len() != arity {
        return Err(DbError::TypeMismatch(format!(
            "statement requires exactly {arity} bind values, but {} were supplied",
            binds.len()
        )));
    }
    if binds
        .iter()
        .any(|value| matches!(value, trixdb_core::Value::Float64(v) if !v.is_finite()))
    {
        return Err(DbError::TypeMismatch(
            "non-finite FLOAT bind values are not supported".to_string(),
        ));
    }
    Ok(())
}

pub fn object_version_matches(object: &ObjectVersion, catalog: &CatalogState) -> bool {
    match object.object_id {
        Some(id) => {
            let present = match object.kind {
                ObjectKind::Table => catalog
                    .table(&object.schema, &object.name)
                    .is_some_and(|table| table.id == id),
                ObjectKind::View => catalog
                    .view(&object.schema, &object.name)
                    .is_some_and(|view| view.id == id),
                ObjectKind::Sequence => catalog
                    .sequence(&object.schema, &object.name)
                    .is_some_and(|sequence| sequence.id == id),
                ObjectKind::Synonym => catalog.synonym(&object.schema, &object.name).is_some(),
                ObjectKind::ProgramUnit => catalog
                    .program_units()
                    .any(|unit| unit.schema == object.schema && unit.name == object.name),
            };
            present
                && (object.definition_version == 0
                    || object.definition_version == catalog.generation())
        }
        None => match object.kind {
            ObjectKind::Table => {
                catalog.table(&object.schema, &object.name).is_none()
                    && catalog.view(&object.schema, &object.name).is_none()
                    && catalog.sequence(&object.schema, &object.name).is_none()
            }
            ObjectKind::View => catalog.view(&object.schema, &object.name).is_none(),
            ObjectKind::Sequence => catalog.sequence(&object.schema, &object.name).is_none(),
            ObjectKind::Synonym => catalog.synonym(&object.schema, &object.name).is_none(),
            ObjectKind::ProgramUnit => !catalog
                .program_units()
                .any(|unit| unit.schema == object.schema && unit.name == object.name),
        },
    }
}

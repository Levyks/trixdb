//! Persistent catalog metadata and its committed in-memory cache.

use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use trixdb_core::{
    ConstraintState, DataType, DbError, Domain, DomainProvenance, PartitionMeta, PartitionSpec,
    UniqueNulls,
};
use trixdb_storage::key_codec;
use trixdb_storage::{Storage, Transaction};

/// Catalog key namespace extensions. All tags are owned by the documented
/// registry in [`crate::upgrade::tag_registry`] (G11.A); storage reserves
/// `0x10..=0x14`, and `0x1A` is the storage format marker (kv.rs).
const META_COUNTER: u8 = crate::upgrade::tag_registry::META_COUNTER;
const META_SEQUENCE_CATALOG: u8 = crate::upgrade::tag_registry::META_SEQUENCE_CATALOG;
const META_PARTITION_BUCKET: u8 = crate::upgrade::tag_registry::META_PARTITION_BUCKET;
const META_VIEW_CATALOG: u8 = crate::upgrade::tag_registry::META_VIEW_CATALOG;
const META_NAMESPACE_CATALOG: u8 = crate::upgrade::tag_registry::META_NAMESPACE_CATALOG;
const META_COMMENT_CATALOG: u8 = crate::upgrade::tag_registry::META_COMMENT_CATALOG;
const META_SYNONYM_CATALOG: u8 = crate::upgrade::tag_registry::META_SYNONYM_CATALOG;
const META_TABLE_EXT_CATALOG: u8 = crate::upgrade::tag_registry::META_TABLE_EXT_CATALOG;
const META_PROGRAM_UNIT_CATALOG: u8 = crate::upgrade::tag_registry::META_PROGRAM_UNIT_CATALOG;

pub use crate::creation::{BindSettings, CompiledSlot, CreationContext, RightsPolicy};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnDef {
    pub name: String,
    pub data_type: DataType,
    pub nullable: bool,
    /// The column is `NOT NULL` only as part of the primary key. Whether that
    /// outlives the key, or is copied with the column, is the dialect's rule.
    pub not_null_from_key: bool,
    /// The declared `NOT NULL`, a constraint with a name and a state of its
    /// own. `nullable` is false only while it always holds.
    pub not_null: Option<Box<NotNullDef>>,
    pub hidden: bool,
    /// Left out of `*` and of an `INSERT` without columns; found by name.
    pub invisible: bool,
    /// SQL expression text captured from DDL. It is parsed and bound at insert
    /// time so deterministic literals and SYSDATE-style defaults both work.
    pub default_sql: Option<String>,
    /// Declared spelling exactly as written in the creating DDL (quotes
    /// stripped), captured per architecture invariant 2 - the canonical
    /// `name` is the case-insensitive resolution key, never the identity.
    /// Empty means the spelling is the canonical key itself (older catalog
    /// objects predating capture, internal synthetic columns).
    pub spelling: String,
    /// MySQL `COLUMN_TYPE` the column was declared with (`int`, `tinyint(1)`,
    /// `char(5)`...); empty for columns created without a MySQL declaration.
    /// Kept as dictionary/provenance spelling only: assignment, comparison,
    /// hashing and keys use the validated typed [`Self::domain`] resolved once
    /// at definition or catalog load (G10.B, G11.B).
    pub declared: String,
    /// Validated logical domain resolved from the declaration and canonical
    /// type at definition or migration time. Never re-parsed on hot paths.
    pub domain: Domain,
    /// Provenance of [`Self::domain`] for stable legacy migration.
    pub domain_provenance: DomainProvenance,
    /// Creation context of this column's default expression (G13.A). The
    /// column's CREATE TABLE context when the table was created, or the ALTER
    /// context that added/replaced the default. `None` on legacy objects means
    /// the owning table's creation context applies.
    pub default_creation: Option<crate::creation::CreationContext>,
}

/// A declared `NOT NULL`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotNullDef {
    pub name: String,
    pub state: ConstraintState,
}

impl ColumnDef {
    /// Declare the column `NOT NULL`, or change the state of that declaration.
    pub fn set_not_null(&mut self, name: String, state: ConstraintState) {
        self.not_null = Some(Box::new(NotNullDef { name, state }));
        self.settle_nullable();
    }

    /// Forget the column's own `NOT NULL`. A primary key keeps it mandatory.
    pub fn drop_not_null(&mut self, in_key: bool) {
        self.not_null = None;
        self.nullable = !in_key;
        self.not_null_from_key = in_key;
    }

    fn settle_nullable(&mut self) {
        let declared = self
            .not_null
            .as_ref()
            .is_some_and(|constraint| constraint.state.always_holds());
        let from_key = self.not_null_from_key || (!self.nullable && self.not_null.is_none());
        self.nullable = !declared && !from_key;
        self.not_null_from_key = from_key && !declared;
    }

    /// New rows may not leave the column NULL.
    pub fn refuses_null(&self) -> bool {
        !self.nullable
            || self
                .not_null
                .as_ref()
                .is_some_and(|constraint| constraint.state.checked_per_row())
    }

    /// The key a comparison probe of this column equals, if the probe is
    /// exactly representable. See [`trixdb_core::probe_domain_key`].
    pub fn probe_key(&self, probe: &trixdb_core::Value) -> Option<trixdb_core::Value> {
        trixdb_core::probe_domain_key(&self.data_type, &self.domain, probe)
    }

    /// The canonical type used in ordered key components for this column.
    /// MySQL `BOOLEAN` is reported as [`DataType::Bool`] but declared as
    /// `tinyint(1)`, whose signed domain stores and keys integers. Text with a
    /// collation is keyed by its weights, a member of an ENUM or SET by its
    /// number.
    pub fn key_data_type(&self) -> DataType {
        match (&self.data_type, &self.domain) {
            (DataType::Bool, Domain::Signed { .. } | Domain::Unsigned { .. })
            | (DataType::Year, _) => DataType::Int64,
            (DataType::Collated { collation, .. }, _) if collation.key_is_text() => {
                DataType::Varchar { max_len: None }
            }
            (DataType::Collated { .. } | DataType::Geometry { .. }, _) => DataType::Bytes,
            (DataType::Enum { .. } | DataType::Set { .. } | DataType::Bit { .. }, _) => {
                DataType::Unsigned { bits: 64 }
            }
            (DataType::Float32, _) => DataType::Float64,
            _ => self.data_type.clone(),
        }
    }

    /// Whether the column's value can be read back from an index key. Weights
    /// of text and numbers of members cannot stand for what was stored.
    pub fn key_holds_value(&self) -> bool {
        match &self.data_type {
            DataType::Collated { collation, .. } => collation.key_is_text(),
            DataType::Enum { .. } | DataType::Set { .. } => false,
            _ => true,
        }
    }

    pub fn visible(
        name: impl Into<String>,
        data_type: DataType,
        nullable: bool,
    ) -> Result<Self, DbError> {
        let domain = Domain::from_data_type(&data_type)?;
        Ok(Self {
            name: name.into(),
            data_type,
            nullable,
            not_null_from_key: false,
            not_null: None,
            hidden: false,
            invisible: false,
            default_sql: None,
            spelling: String::new(),
            declared: String::new(),
            default_creation: None,
            domain,
            domain_provenance: DomainProvenance::CanonicalType,
        })
    }

    /// Attach a captured declaration and resolve the stored domain once.
    pub fn set_declared(&mut self, declared: impl Into<String>) -> Result<(), DbError> {
        let declared = declared.into();
        if declared.trim().is_empty() {
            self.declared = String::new();
            self.domain = Domain::from_data_type(&self.data_type)?;
            self.domain_provenance = DomainProvenance::CanonicalType;
        } else {
            let resolved = Domain::from_data_type_and_declared(&self.data_type, &declared)?;
            let provenance = if resolved == Domain::from_data_type(&self.data_type)? {
                DomainProvenance::CanonicalType
            } else {
                DomainProvenance::Declaration
            };
            self.declared = declared;
            self.domain = resolved;
            self.domain_provenance = provenance;
        }
        Ok(())
    }

    /// Re-resolve after a type change (ALTER ... MODIFY).
    pub fn set_data_type(&mut self, data_type: DataType) -> Result<(), DbError> {
        self.data_type = data_type;
        let declared = self.declared.clone();
        self.set_declared(declared)
    }

    /// Reopen-time validation of the typed domain against its canonical type
    /// and (when present) its declaration. Legacy records migrated without a
    /// declaration still carry the canonical effective domain.
    pub fn validate_domain(&self) -> Result<(), DbError> {
        self.domain.validate()?;
        // The pre-collation catalog compared operator keys as raw bytes, so a
        // legacy migrated column must not carry a case-insensitive collation.
        if self.domain_provenance == DomainProvenance::LegacyUnknown
            && matches!(
                self.domain,
                Domain::Text {
                    collation: trixdb_core::CollationId::UTF8MB4_GENERAL_CI,
                    ..
                }
            )
        {
            return Err(DbError::Storage(format!(
                "legacy column {} carries a case-insensitive collation",
                self.name
            )));
        }
        let expected = if self.declared.trim().is_empty() {
            Domain::from_data_type(&self.data_type)?
        } else {
            Domain::from_data_type_and_declared(&self.data_type, &self.declared)?
        };
        if self.domain != expected && self.domain_provenance != DomainProvenance::LegacyUnknown {
            return Err(DbError::Storage(format!(
                "column {} typed domain does not match its stored type/declaration",
                self.name
            )));
        }
        Ok(())
    }

    /// Whether the column carries a `NOT NULL` of its own.
    pub fn declares_not_null(&self) -> bool {
        !self.nullable && !self.not_null_from_key
    }

    /// Make the column mandatory as part of the primary key.
    pub fn require_for_key(&mut self) {
        if self.nullable {
            self.nullable = false;
            self.not_null_from_key = true;
        }
    }

    /// The column left the primary key. Where the key `declares` its columns
    /// `NOT NULL`, they stay so.
    pub fn release_from_key(&mut self, declares: bool) {
        if self.not_null_from_key {
            self.nullable = !declares;
            self.not_null_from_key = false;
        } else if self.not_null.is_some() {
            self.nullable = true;
            self.settle_nullable();
        }
    }

    /// The declared spelling when captured, else the canonical key. Oracle
    /// dictionary representations display the canonical key (correct per
    /// Oracle semantics); MySQL representations display this spelling.
    pub fn display_spelling(&self) -> &str {
        if self.spelling.is_empty() {
            &self.name
        } else {
            &self.spelling
        }
    }

    pub fn hidden_rowid() -> Self {
        Self {
            name: "_ROWID".into(),
            data_type: DataType::Int64,
            nullable: false,
            not_null_from_key: false,
            not_null: None,
            hidden: true,
            invisible: false,
            default_sql: None,
            spelling: String::new(),
            declared: String::new(),
            domain: Domain::Signed { bits: 64 },
            domain_provenance: DomainProvenance::CanonicalType,
            default_creation: None,
        }
    }
}

/// A name in its resolution form and as it was written. An empty spelling means
/// the two are the same, as in a dialect that shows its resolution keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Label {
    pub key: String,
    pub spelling: String,
}

impl Label {
    pub fn shown(&self) -> &str {
        shown_name(&self.key, &self.spelling)
    }
}

fn shown_name<'a>(key: &'a str, spelling: &'a str) -> &'a str {
    if spelling.is_empty() { key } else { spelling }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexColumnDef {
    pub column_idx: usize,
    pub desc: bool,
    /// The declared prefix length. Entries hold the whole value, so it is
    /// shown but changes no result; a unique index has none.
    #[serde(default)]
    pub prefix: Option<u32>,
}

/// What an index declares beside its keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexAttributes {
    pub comment: String,
    /// Maintained, and unique if declared so, but never read by a plan.
    pub invisible: bool,
    /// Made for a foreign key that had no index; a declared index that covers
    /// the key takes its place.
    pub supports_key: bool,
    /// MySQL `SPATIAL` index: geometry keys with R-tree kind metadata.
    pub spatial: bool,
}

/// Logical kind of an index definition (K3). A `PrimaryAlias` is the catalog
/// representation of a user-defined primary key: it preserves constraint
/// naming, dictionary visibility and optimizer point/range eligibility, but
/// it is backed by the row key itself rather than physical secondary entries —
/// unpartitioned row-key existence and write conflict already enforce PK
/// uniqueness, and partitioned tables use the global PK guard. Aliases never
/// produce secondary writes, backfills or secondary lookups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexKind {
    PrimaryAlias,
    Secondary,
    /// A MySQL FULLTEXT index: a logical inverted index over textual columns.
    /// It has no physical ordered secondary entries; MATCH reads the table's
    /// rows through the table full-text evaluator.
    Fulltext,
}

/// Whether an index backs a declared constraint — and therefore appears in
/// USER_CONSTRAINTS/ALL_CONSTRAINTS — or is a bare index existing purely as
/// an access structure. Oracle and MySQL agree on the rule: uniqueness
/// declared in the table definition (inline or table-level) is a constraint;
/// a standalone CREATE UNIQUE INDEX is not. Enforcement is identical either
/// way — provenance is purely dictionary truth, never a behavioral switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConstraintProvenance {
    /// Declared PRIMARY KEY constraint — dictionary type 'P'.
    PrimaryKey,
    /// Declared UNIQUE constraint — dictionary type 'U'.
    Unique,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexDef {
    pub id: u32,
    pub name: String,
    pub columns: Vec<IndexColumnDef>,
    pub unique: bool,
    pub kind: IndexKind,
    pub nulls: UniqueNulls,
    /// Declared spelling as written in DDL; empty = canonical key. See
    /// [`ColumnDef::spelling`] for the identity-vs-key contract.
    pub spelling: String,
    /// Constraint provenance: `Some` when this index backs a declared
    /// PRIMARY KEY/UNIQUE constraint, `None` for bare indexes. Drives
    /// constraint-visibility in the dictionary; enforcement never reads it.
    pub constraint: Option<ConstraintProvenance>,
    /// Enforcement and validation state of the backing constraint.
    #[serde(default)]
    pub state: ConstraintState,
    #[serde(default)]
    pub attributes: IndexAttributes,
    /// The index the constraint's author asked for, when it is not one of the
    /// constraint's own name.
    pub key_index: Option<KeyIndexRef>,
}

/// The index a key constraint is declared to use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyIndexRef {
    pub name: String,
    /// It came with the constraint and goes with it. Otherwise it is an index
    /// of its own that cannot be dropped while the constraint uses it.
    pub owned: bool,
    /// Whether it was declared unique.
    pub unique: bool,
}

impl IndexDef {
    /// The declared spelling when captured, else the canonical key.
    pub fn display_spelling(&self) -> &str {
        shown_name(&self.name, &self.spelling)
    }

    /// Whether the first keys are `columns`, in that order.
    pub fn starts_with(&self, columns: &[usize]) -> bool {
        self.columns.len() >= columns.len()
            && self
                .columns
                .iter()
                .zip(columns)
                .all(|(column, slot)| column.column_idx == *slot)
    }

    /// Two rows with equal keys cannot be stored, not even within a
    /// transaction.
    pub fn refuses_duplicates(&self) -> bool {
        self.unique && self.state.checked_per_row()
    }

    /// No two stored rows have equal keys.
    pub fn proves_unique(&self) -> bool {
        self.unique && self.state.always_holds()
    }

    /// The name of the index a reader of the dictionary sees for this entry.
    /// `None` when the constraint uses another index, or has none because it
    /// is disabled.
    pub fn listed_name(&self) -> Option<&str> {
        match &self.key_index {
            Some(key) if key.owned => Some(&key.name),
            Some(_) => None,
            None if self.constraint.is_some() && !self.state.enabled && !self.state.deferrable => {
                None
            }
            None => Some(&self.name),
        }
    }

    pub fn is_primary_alias(&self) -> bool {
        self.kind == IndexKind::PrimaryAlias
    }

    /// Whether this index produces physical secondary entries. Only
    /// secondaries write `t|02|i` keys, participate in unique-index guards
    /// and are eligible for secondary scan paths.
    pub fn is_physical_secondary(&self) -> bool {
        self.kind == IndexKind::Secondary
    }

    /// Whether this is a text-search index.
    pub fn is_fulltext(&self) -> bool {
        self.kind == IndexKind::Fulltext
    }
}

/// Kind of a table-local catalog dependency edge (G11.B). Lists are persisted
/// with the immutable table record and published only from commit completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DependencyKind {
    Trigger,
    Check,
    ForeignKey,
    View,
    Routine,
    Partition,
    Statistics,
}

impl DependencyKind {
    /// Whether the edge is drawn by another catalog object rather than by the
    /// table record itself.
    pub fn is_external(self) -> bool {
        matches!(self, Self::Trigger | Self::View | Self::Routine)
    }

    pub fn tag(self) -> u8 {
        match self {
            Self::Trigger => 1,
            Self::Check => 2,
            Self::ForeignKey => 3,
            Self::View => 4,
            Self::Routine => 5,
            Self::Partition => 6,
            Self::Statistics => 7,
        }
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            1 => Self::Trigger,
            2 => Self::Check,
            3 => Self::ForeignKey,
            4 => Self::View,
            5 => Self::Routine,
            6 => Self::Partition,
            7 => Self::Statistics,
            _ => return None,
        })
    }
}

/// One entry in a table's dependency list: stable name, kind, optional object
/// id and the referenced definition version observed at capture time.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ObjectDependency {
    pub kind: DependencyKind,
    pub name: String,
    pub target_id: Option<u32>,
    pub definition_version: u64,
}

fn check_key_arity(columns: usize, values: usize) -> Result<(), DbError> {
    if columns != values {
        return Err(DbError::TypeMismatch(format!(
            "key tuple arity mismatch: {columns} columns for {values} values"
        )));
    }
    Ok(())
}

pub use crate::creation::DefinitionKey;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableDef {
    pub id: u32,
    pub schema: String,
    pub name: String,
    /// Declared spelling as written in the creating DDL; empty = canonical
    /// key. See [`ColumnDef::spelling`] for the identity-vs-key contract.
    pub spelling: String,
    /// Physical row columns in canonical storage order. If a table has no
    /// user-defined primary key, a hidden `_ROWID` column is appended.
    pub columns: Vec<ColumnDef>,
    pub primary_key: Vec<usize>,
    pub indexes: Vec<IndexDef>,
    pub partition: Option<PartitionSpec>,
    /// Language context the table was created under (D3.5). Column defaults
    /// re-bind against this context, never the caller's dialect.
    pub creation: crate::creation::CreationContext,
    pub checks: Vec<CheckDef>,
    pub foreign_keys: Vec<ForeignKeyDef>,
    /// Per-object definition version, incremented on every committed rewrite
    /// of the persisted record. Zero denotes a legacy record written before
    /// versions were tracked; persist bumps it to one on the next write.
    pub definition_version: u64,
    /// Table-local dependency records (triggers, checks, foreign keys, views,
    /// routines, partitions and statistics). Immutable on each published cut.
    pub dependencies: Vec<ObjectDependency>,
}

/// A constraint of one table: what it is, with its place among those.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstraintPlace {
    /// Index into the table's indexes.
    Key(usize),
    Check(usize),
    ForeignKey(usize),
    /// The slot of the column.
    NotNull(usize),
}

/// Declared CHECK constraint. The predicate is stored as SQL text and bound
/// under the table's creation context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckDef {
    pub name: String,
    /// Declared spelling; empty when it is the canonical key.
    #[serde(default)]
    pub spelling: String,
    pub expr_sql: String,
    /// Context of the DDL that added this CHECK (G13.A); `None` on legacy
    /// objects means the owning table's creation context.
    pub creation: Option<crate::creation::CreationContext>,
    /// Enforcement and validation state of the constraint.
    #[serde(default)]
    pub state: ConstraintState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeleteRule {
    NoAction,
    /// Acts as `NoAction`; kept apart because a definition reads back as written.
    Restrict,
    Cascade,
    SetNull,
}

/// Declared foreign key. `columns` and `parent_columns` are column slots held
/// in the key order of the referenced primary key or unique index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForeignKeyDef {
    pub name: String,
    /// Declared spelling; empty when it is the canonical key.
    #[serde(default)]
    pub spelling: String,
    pub columns: Vec<usize>,
    pub parent_schema: String,
    pub parent_table: String,
    pub parent_columns: Vec<usize>,
    pub on_delete: DeleteRule,
    /// What a changed parent key does to its children; same actions.
    pub on_update: DeleteRule,
    /// Enforcement and validation state of the constraint.
    #[serde(default)]
    pub state: ConstraintState,
}

impl CheckDef {
    pub fn display_spelling(&self) -> &str {
        shown_name(&self.name, &self.spelling)
    }
}

impl ForeignKeyDef {
    pub fn display_spelling(&self) -> &str {
        shown_name(&self.name, &self.spelling)
    }
}

impl TableDef {
    /// Convert text partition components to their comparison weights. Bounds
    /// retain their original spelling in the catalog for metadata rendering.
    pub fn partition_key_value(
        &self,
        column: usize,
        value: &trixdb_core::Value,
    ) -> Result<trixdb_core::Value, DbError> {
        let definition = &self.columns[column];
        if value.is_null()
            || !matches!(definition.data_type, DataType::Collated { collation, .. } if !collation.key_is_text())
        {
            return Ok(value.clone());
        }
        definition.domain.canonical_key(value)
    }

    /// Produce comparison-only bounds for schemes containing weighted text.
    /// Other schemes borrow their catalog bounds unchanged.
    pub fn partition_comparison_bounds<'a>(
        &self,
        parts: &'a [PartitionMeta],
    ) -> Result<std::borrow::Cow<'a, [PartitionMeta]>, DbError> {
        let Some(PartitionSpec::Fixed { key, .. }) = &self.partition else {
            return Ok(parts.into());
        };
        if !key.iter().any(|part| matches!(self.columns[part.column_idx].data_type, DataType::Collated { collation, .. } if !collation.key_is_text())) {
            return Ok(parts.into());
        }
        let mut normalized = parts.to_vec();
        for partition in &mut normalized {
            match &mut partition.bounds {
                trixdb_core::PartitionBounds::RangeUpper(bounds) => {
                    for (bound, component) in bounds.iter_mut().zip(key) {
                        if let trixdb_core::PartitionBoundValue::Value(value) = bound {
                            *value = self.partition_key_value(component.column_idx, value)?;
                        }
                    }
                }
                trixdb_core::PartitionBounds::List { values, .. } => {
                    for tuple in values {
                        for (value, component) in tuple.iter_mut().zip(key) {
                            *value = self.partition_key_value(component.column_idx, value)?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(normalized.into())
    }

    pub fn partition_comparison_row<'a>(
        &self,
        row: &'a [trixdb_core::Value],
    ) -> Result<std::borrow::Cow<'a, [trixdb_core::Value]>, DbError> {
        let mut row = std::borrow::Cow::Borrowed(row);
        if let Some(PartitionSpec::Fixed { key, .. }) = &self.partition {
            for component in key {
                if component.function == trixdb_core::PartitionKeyFunction::None
                    && matches!(self.columns[component.column_idx].data_type, DataType::Collated { collation, .. } if !collation.key_is_text())
                {
                    let value = &mut row.to_mut()[component.column_idx];
                    *value = self.partition_key_value(component.column_idx, value)?;
                }
            }
        }
        Ok(row)
    }
    pub fn qualified_name(&self) -> String {
        format!("{}.{}", self.schema, self.name)
    }

    /// The declared spelling when captured, else the canonical key.
    pub fn display_spelling(&self) -> &str {
        if self.spelling.is_empty() {
            &self.name
        } else {
            &self.spelling
        }
    }

    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|column| column.name == name)
    }

    /// New rows may not leave the column at `slot` NULL: by its own
    /// declaration, or as part of a primary key the rows are not stored by.
    pub fn refuses_null(&self, slot: usize) -> bool {
        self.columns[slot].refuses_null()
            || self.indexes.iter().any(|index| {
                index.constraint == Some(ConstraintProvenance::PrimaryKey)
                    && index.state.checked_per_row()
                    && index.columns.iter().any(|key| key.column_idx == slot)
            })
    }

    /// Where the constraint called `name` is.
    pub fn constraint(&self, name: &str) -> Option<ConstraintPlace> {
        let found = |at: Option<usize>, place: fn(usize) -> ConstraintPlace| at.map(place);
        found(
            self.indexes
                .iter()
                .position(|index| index.constraint.is_some() && index.name == name),
            ConstraintPlace::Key,
        )
        .or_else(|| {
            found(
                self.checks.iter().position(|check| check.name == name),
                ConstraintPlace::Check,
            )
        })
        .or_else(|| {
            found(
                self.foreign_keys.iter().position(|key| key.name == name),
                ConstraintPlace::ForeignKey,
            )
        })
        .or_else(|| {
            found(
                self.columns.iter().position(|column| {
                    column
                        .not_null
                        .as_ref()
                        .is_some_and(|constraint| constraint.name == name)
                }),
                ConstraintPlace::NotNull,
            )
        })
    }

    pub fn constraint_state(&self, place: ConstraintPlace) -> ConstraintState {
        match place {
            ConstraintPlace::Key(at) => self.indexes[at].state,
            ConstraintPlace::Check(at) => self.checks[at].state,
            ConstraintPlace::ForeignKey(at) => self.foreign_keys[at].state,
            ConstraintPlace::NotNull(at) => self.columns[at]
                .not_null
                .as_ref()
                .map_or(ConstraintState::DISABLED, |constraint| constraint.state),
        }
    }

    /// Every constraint with its name and state.
    pub fn constraint_states(&self) -> impl Iterator<Item = (&str, ConstraintState)> {
        self.indexes
            .iter()
            .filter(|index| index.constraint.is_some())
            .map(|index| (index.name.as_str(), index.state))
            .chain(
                self.checks
                    .iter()
                    .map(|check| (check.name.as_str(), check.state)),
            )
            .chain(
                self.foreign_keys
                    .iter()
                    .map(|key| (key.name.as_str(), key.state)),
            )
            .chain(self.columns.iter().filter_map(|column| {
                column
                    .not_null
                    .as_ref()
                    .map(|constraint| (constraint.name.as_str(), constraint.state))
            }))
    }

    pub fn pk_values(&self, row: &[trixdb_core::Value]) -> Vec<trixdb_core::Value> {
        self.primary_key
            .iter()
            .map(|index| row[*index].clone())
            .collect()
    }

    /// Iterate only the indexes that produce physical secondary entries.
    /// Primary-key aliases are logical catalog objects backed by the row key;
    /// they never write `t|02|i` entries, unique guards or backfill rows and
    /// are never targets of secondary scan paths.
    pub fn physical_indexes(&self) -> impl Iterator<Item = &IndexDef> {
        self.indexes
            .iter()
            .filter(|index| index.is_physical_secondary())
    }

    /// The secondary indexes a plan may read.
    pub fn usable_indexes(&self) -> impl Iterator<Item = &IndexDef> {
        self.physical_indexes()
            .filter(|index| !index.attributes.invisible)
    }

    /// Canonical key form of `values`, component `i` taken in the resolved
    /// domain of column `slots[i]`. Writes, probes, uniqueness guards and
    /// referential checks all encode through this (G10.C). A missing or extra
    /// component is a bug in the key-construction path, not a partial key.
    pub fn canonical_slots(
        &self,
        slots: &[usize],
        values: &[trixdb_core::Value],
    ) -> Result<Vec<trixdb_core::Value>, DbError> {
        check_key_arity(slots.len(), values.len())?;
        slots
            .iter()
            .zip(values)
            .map(|(slot, value)| self.columns[*slot].domain.canonical_key(value))
            .collect()
    }

    pub fn canonical_pk(
        &self,
        values: &[trixdb_core::Value],
    ) -> Result<Vec<trixdb_core::Value>, DbError> {
        self.canonical_slots(&self.primary_key, values)
    }

    pub fn canonical_index(
        &self,
        index: &IndexDef,
        values: &[trixdb_core::Value],
    ) -> Result<Vec<trixdb_core::Value>, DbError> {
        check_key_arity(index.columns.len(), values.len())?;
        index
            .columns
            .iter()
            .zip(values)
            .map(|(column, value)| self.columns[column.column_idx].domain.canonical_key(value))
            .collect()
    }

    pub fn index_values(
        &self,
        index: &IndexDef,
        row: &[trixdb_core::Value],
    ) -> Vec<trixdb_core::Value> {
        index
            .columns
            .iter()
            .map(|column| row[column.column_idx].clone())
            .collect()
    }

    pub fn partition_column_names(&self) -> Vec<&str> {
        self.partition
            .as_ref()
            .map(|spec| {
                spec.key_columns()
                    .into_iter()
                    .filter_map(|slot| self.columns.get(slot))
                    .map(|column| column.name.as_str())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Replace one dependency edge kind from local definition records and
    /// keep the list sorted for deterministic persistence. Checks, foreign
    /// keys and the partition spec are derived here; the DDL layer derives the
    /// external edges once per statement. Statistics are not catalog records:
    /// they carry the definition version they were gathered from.
    pub fn refresh_local_dependencies(&mut self) {
        self.dependencies.retain(|dep| {
            !matches!(
                dep.kind,
                DependencyKind::Check | DependencyKind::ForeignKey | DependencyKind::Partition
            )
        });
        for check in &self.checks {
            self.dependencies.push(ObjectDependency {
                kind: DependencyKind::Check,
                name: check.name.clone(),
                target_id: None,
                definition_version: self.definition_version,
            });
        }
        for key in &self.foreign_keys {
            self.dependencies.push(ObjectDependency {
                kind: DependencyKind::ForeignKey,
                name: key.name.clone(),
                target_id: None,
                definition_version: self.definition_version,
            });
        }
        let partition_columns: Vec<String> = self
            .partition_column_names()
            .into_iter()
            .map(str::to_string)
            .collect();
        for column in partition_columns {
            self.dependencies.push(ObjectDependency {
                kind: DependencyKind::Partition,
                name: column,
                target_id: None,
                definition_version: self.definition_version,
            });
        }
        self.dependencies.sort_by(|a, b| {
            (a.kind.tag(), &a.name, a.target_id).cmp(&(b.kind.tag(), &b.name, b.target_id))
        });
        self.dependencies.dedup();
    }
}

/// The optimizer algorithm recorded for a MySQL view. MySQL treats the
/// algorithm as a hint to view merging, not a change to result semantics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ViewAlgorithm {
    #[default]
    Undefined,
    Merge,
    TempTable,
}

impl ViewAlgorithm {
    pub fn tag(self) -> u8 {
        match self {
            Self::Undefined => 0,
            Self::Merge => 1,
            Self::TempTable => 2,
        }
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            0 => Self::Undefined,
            1 => Self::Merge,
            2 => Self::TempTable,
            _ => return None,
        })
    }

    pub fn mysql_name(self) -> &'static str {
        match self {
            Self::Undefined => "UNDEFINED",
            Self::Merge => "MERGE",
            Self::TempTable => "TEMPTABLE",
        }
    }
}

/// MySQL `WITH [CASCADED | LOCAL] CHECK OPTION` recorded on a view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ViewCheckOption {
    #[default]
    None,
    Cascaded,
    Local,
}

impl ViewCheckOption {
    pub fn tag(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Cascaded => 1,
            Self::Local => 2,
        }
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            0 => Self::None,
            1 => Self::Cascaded,
            2 => Self::Local,
            _ => return None,
        })
    }

    pub fn mysql_name(self) -> &'static str {
        match self {
            Self::None => "NONE",
            Self::Cascaded => "CASCADED",
            Self::Local => "LOCAL",
        }
    }
}

/// Persistent definition of a read-only relational view. The defining query is
/// stored as normalized SQL text and re-planned for each execution. Column
/// names/types are captured at CREATE/REPLACE time so dependency changes that
/// alter the shape of the query are reported as invalid views rather than
/// silently changing result metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewDef {
    pub id: u32,
    pub schema: String,
    pub name: String,
    /// Declared spelling as written in DDL; empty = canonical key.
    pub spelling: String,
    pub query_sql: String,
    pub columns: Vec<ColumnDef>,
    /// Language context the view was created under (D3.5). The stored query
    /// text re-parses and re-binds against this context at every use, never
    /// the caller's dialect.
    pub creation: crate::creation::CreationContext,
    /// Per-object definition version (0 = legacy record).
    pub definition_version: u64,
    /// Requested MySQL ALGORITHM (`UNDEFINED` unless declared).
    #[serde(default)]
    pub algorithm: ViewAlgorithm,
    /// Execution rights policy: MySQL `SQL SECURITY DEFINER` (the default)
    /// or `SQL SECURITY INVOKER` (`CurrentUser`).
    #[serde(default)]
    pub rights: crate::creation::RightsPolicy,
    /// MySQL `WITH CHECK OPTION` clause recorded on this view.
    #[serde(default)]
    pub check_option: ViewCheckOption,
    /// MySQL definer account user. Empty for Oracle views and legacy records,
    /// which run as the owning schema.
    #[serde(default)]
    pub definer_user: String,
    /// MySQL definer account host; empty means `%`/legacy record.
    #[serde(default)]
    pub definer_host: String,
    /// Principal id of the definer when known; zero falls back to the creation
    /// owner (legacy/Oracle) or the embedded owner.
    #[serde(default)]
    pub definer_id: u64,
}

impl ViewDef {
    pub fn qualified_name(&self) -> String {
        format!("{}.{}", self.schema, self.name)
    }

    /// The declared spelling when captured, else the canonical key.
    pub fn display_spelling(&self) -> &str {
        if self.spelling.is_empty() {
            &self.name
        } else {
            &self.spelling
        }
    }

    /// The user whose privileges a definer-rights view runs with.
    pub fn definer_name(&self) -> &str {
        if self.definer_user.is_empty() {
            &self.schema
        } else {
            &self.definer_user
        }
    }

    /// The stable principal id of the definer, or zero for the unrestricted
    /// embedded owner. Oracle and legacy records fall back to the creation
    /// owner captured with the schema.
    pub fn definer_owner_id(&self) -> u64 {
        if self.definer_id != 0 {
            self.definer_id
        } else if self.definer_user.is_empty() {
            self.creation.owner_id
        } else {
            0
        }
    }

    /// The MySQL definer host shown by `SHOW CREATE VIEW`.
    pub fn definer_host_name(&self) -> &str {
        if self.definer_host.is_empty() {
            "%"
        } else {
            &self.definer_host
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SequenceDef {
    pub id: u32,
    pub schema: String,
    pub name: String,
    pub start: i64,
    pub increment: i64,
    pub min_value: Option<i64>,
    pub max_value: Option<i64>,
    pub cycle: bool,
    /// Per-object definition version (0 = legacy record).
    pub definition_version: u64,
}

/// Target of a `COMMENT ON TABLE` or `COMMENT ON COLUMN` metadata entry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CommentTarget {
    Table {
        schema: String,
        table: String,
    },
    Column {
        schema: String,
        table: String,
        column: String,
    },
}

/// What a stored program unit is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ProgramUnitKind {
    Procedure,
    Function,
    PackageSpec,
    PackageBody,
    Trigger,
    /// A scheduled event.
    Event,
    /// A user-defined SQL type (`CREATE TYPE ... AS OBJECT|TABLE|VARRAY`).
    Type,
}

impl ProgramUnitKind {
    pub fn tag(self) -> u8 {
        match self {
            Self::Procedure => 1,
            Self::Function => 2,
            Self::PackageSpec => 3,
            Self::PackageBody => 4,
            Self::Trigger => 5,
            Self::Event => 6,
            Self::Type => 7,
        }
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            1 => Self::Procedure,
            2 => Self::Function,
            3 => Self::PackageSpec,
            4 => Self::PackageBody,
            5 => Self::Trigger,
            6 => Self::Event,
            7 => Self::Type,
            _ => return None,
        })
    }

    /// The Oracle `OBJECT_TYPE` name.
    pub fn object_type(self) -> &'static str {
        match self {
            Self::Procedure => "PROCEDURE",
            Self::Function => "FUNCTION",
            Self::PackageSpec => "PACKAGE",
            Self::PackageBody => "PACKAGE BODY",
            Self::Trigger => "TRIGGER",
            Self::Event => "EVENT",
            Self::Type => "TYPE",
        }
    }
}

/// A stored PL/SQL program unit. The source is the full `CREATE` text; it is
/// parsed under the persisted creation context, so replacing a unit takes
/// effect immediately and callers in another dialect never rebind it under
/// their own language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramUnitDef {
    pub schema: String,
    pub name: String,
    pub kind: ProgramUnitKind,
    pub source: String,
    /// Captured creation language/schema/settings (G13.A).
    pub creation: crate::creation::CreationContext,
    /// Effective rights policy (`AUTHID`); triggers are always definer rights.
    pub rights: crate::creation::RightsPolicy,
    /// Principal id of the owning user at creation, so a user dropped and
    /// recreated under the same name is not the definer. Zero for legacy units
    /// and for owners without a principal record (the embedded owner).
    pub owner_id: u64,
    /// Per-object definition version (0 = legacy record).
    pub definition_version: u64,
    /// The relations and units, as `(schema, name)`, the source named that
    /// existed when it was stored. One that no longer resolves makes the unit
    /// `INVALID` until it exists again.
    #[serde(default)]
    pub references: Vec<(String, String)>,
    #[serde(default)]
    pub attributes: crate::unit::UnitAttributes,
    /// The interpreter's compiled form of `source`.
    #[serde(skip)]
    pub compiled: crate::creation::CompiledSlot,
}

/// Persistent definition of an Oracle synonym (`CREATE SYNONYM`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SynonymDef {
    pub schema: String,
    pub name: String,
    pub target_schema: String,
    pub target_name: String,
    /// Per-object definition version (0 = legacy record).
    pub definition_version: u64,
}

/// Global temporary table commit persistence mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TempTableScope {
    DeleteRows,
    PreserveRows,
}

/// Oracle identity column generation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IdentityGeneration {
    Always,
    ByDefault,
    ByDefaultOnNull,
    /// MySQL `AUTO_INCREMENT`: generates for an omitted, NULL or zero value
    /// and continues after the largest value supplied.
    AutoIncrement,
}

/// Identity column backing sequence metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityDef {
    pub generation: IdentityGeneration,
    pub sequence_schema: String,
    pub sequence_name: String,
}

/// Additive per-column Oracle DDL metadata persisted alongside [`TableDef`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ColumnExtras {
    #[serde(default)]
    pub default_on_null: bool,
    #[serde(default)]
    pub generated_expr_sql: Option<String>,
    #[serde(default)]
    pub identity: Option<IdentityDef>,
    /// Context of the DDL that added the generated expression (G13.A); `None`
    /// on legacy objects means the owning table's creation context.
    #[serde(default)]
    pub generated_creation: Option<crate::creation::CreationContext>,
    /// Declared `STORED`. Values are kept with the row either way.
    #[serde(default)]
    pub stored: bool,
    /// An update that changes the row and does not name the column sets it to
    /// the statement time.
    #[serde(default)]
    pub on_update_now: bool,
}

impl ColumnExtras {
    pub fn is_empty(&self) -> bool {
        !self.default_on_null
            && self.generated_expr_sql.is_none()
            && self.identity.is_none()
            && self.generated_creation.is_none()
            && !self.on_update_now
    }
}

/// Additive per-table Oracle DDL metadata persisted in `META_TABLE_EXT_CATALOG`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TableExtras {
    #[serde(default)]
    pub temporary: Option<TempTableScope>,
    #[serde(default)]
    pub columns: BTreeMap<String, ColumnExtras>,
    /// The defining query of a materialized view, which is stored as a table
    /// that `DBMS_MVIEW.REFRESH` repopulates from this text.
    #[serde(default)]
    pub materialized_query: Option<String>,
    /// Declared table options that a definition shows again, by name.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
    /// When the table was created, in microseconds since the epoch, UTC.
    #[serde(default)]
    pub created: i64,
}

impl TableExtras {
    /// Oracle tables disallow cross-partition updates unless explicitly enabled.
    /// Other creation dialects retain unrestricted row movement.
    pub fn allows_row_movement(&self, dialect: trixdb_core::Dialect) -> bool {
        if dialect != trixdb_core::Dialect::Oracle {
            return true;
        }
        match self.options.get("ROW_MOVEMENT").map(String::as_str) {
            Some("ENABLED") => true,
            Some("DISABLED") => false,
            _ => false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.temporary.is_none()
            && self.materialized_query.is_none()
            && self.options.is_empty()
            && self.created == 0
            && self.columns.values().all(ColumnExtras::is_empty)
    }
}

/// A `(schema, name)` map key looked up by borrowed parts. Catalog maps are
/// keyed by owned name pairs; resolving a statement's names must not allocate
/// two strings for every lookup.
trait NameKey {
    fn parts(&self) -> (&str, &str);
}

impl NameKey for (String, String) {
    fn parts(&self) -> (&str, &str) {
        (&self.0, &self.1)
    }
}

impl NameKey for (&str, &str) {
    fn parts(&self) -> (&str, &str) {
        (self.0, self.1)
    }
}

impl<'a> Borrow<dyn NameKey + 'a> for (String, String) {
    fn borrow(&self) -> &(dyn NameKey + 'a) {
        self
    }
}

impl PartialEq for dyn NameKey + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn NameKey + '_ {}

impl PartialOrd for dyn NameKey + '_ {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Ordered as the owned pair orders: by schema, then name.
impl Ord for dyn NameKey + '_ {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.parts().cmp(&other.parts())
    }
}

/// One immutable committed catalog state (C3). Every reader that pins this
/// Arc observes a single consistent cut — tables, views, sequences, partition
/// membership and the destructive schema generation never skew against each
/// other, because the state itself is immutable and publication is one
/// atomic pointer swap.
#[derive(Debug, Default, Clone)]
pub struct CatalogState {
    tables: Arc<BTreeMap<(String, String), Arc<TableDef>>>,
    views: Arc<BTreeMap<(String, String), Arc<ViewDef>>>,
    sequences: Arc<BTreeMap<(String, String), Arc<SequenceDef>>>,
    /// Latest committed partition metadata by table. Partition DDL and
    /// interval-partition creation are catalog operations; Oracle exposes
    /// their committed effects globally rather than making namespace membership
    /// part of a reader's row snapshot.
    partitions: Arc<BTreeMap<u32, Vec<PartitionMeta>>>,
    /// Stable namespace identities: schema name → user id assigned once at
    /// first registration and never renumbered, persisted in the catalog
    /// keyspace. Oracle user ids are arbitrary unique integers; allocation
    /// order, not name order, decides them.
    namespaces: Arc<BTreeMap<String, u64>>,
    principals: Arc<BTreeMap<String, crate::principal::Principal>>,
    /// Grant records and whether each carries its grant or admin option.
    grants: Arc<BTreeMap<crate::principal::GrantKey, (bool, u64)>>,
    /// Table/view/column comments (`COMMENT ON TABLE / COLUMN`).
    comments: Arc<BTreeMap<CommentTarget, (String, u64)>>,
    /// Oracle synonyms (`CREATE [OR REPLACE] [PUBLIC] SYNONYM`).
    synonyms: Arc<BTreeMap<(String, String), Arc<SynonymDef>>>,
    /// Stored procedures, functions, packages and triggers.
    program_units: Arc<BTreeMap<(String, ProgramUnitKind, String), Arc<ProgramUnitDef>>>,
    /// Additive per-table / per-column Oracle DDL metadata (GTT scope,
    /// identity columns, DEFAULT ON NULL, virtual generated columns).
    table_extras: Arc<BTreeMap<u32, Arc<TableExtras>>>,
    /// Session-local temporary tables overlaid on this cut. They shadow a
    /// persistent table of the same name only for the session that owns them
    /// and are never persisted into the base catalog.
    session_tables: Arc<BTreeMap<(String, String), Arc<TableDef>>>,
    /// Extras of `session_tables`, keyed by their table ids.
    session_table_extras: Arc<BTreeMap<u32, Arc<TableExtras>>>,
    /// Monotonic committed-catalog version. SQL plan caches key on this
    /// generation so DDL and interval-partition publication invalidate cached
    /// object shapes without every read paying a catalog reload. Never
    /// decrements and is never reused across drop/recreate.
    generation: u64,
    /// Advisory optimizer statistics, shared by every later cut.
    statistics: Arc<crate::statistics::StatisticsStore>,
    /// Artifacts derived from `program_units` (the trigger-by-table index).
    /// Later cuts share the slot until a program unit changes.
    unit_index: Arc<crate::creation::CompiledSlot>,
    /// Parsed forms of stored view queries and column defaults. Later cuts
    /// share it until a table or a view changes.
    definitions: Arc<crate::creation::DefinitionCache>,
}

impl CatalogState {
    pub fn statistics(&self) -> &crate::statistics::StatisticsStore {
        &self.statistics
    }

    /// The first kind of persisted object in which the two cuts differ.
    /// Generation, statistics and compiled caches are not persisted.
    pub fn contents_difference(&self, other: &CatalogState) -> Option<&'static str> {
        [
            ("tables", self.tables == other.tables),
            ("views", self.views == other.views),
            ("sequences", self.sequences == other.sequences),
            ("partitions", self.partitions == other.partitions),
            ("namespaces", self.namespaces == other.namespaces),
            ("principals", self.principals == other.principals),
            ("grants", self.grants == other.grants),
            ("comments", self.comments == other.comments),
            ("synonyms", self.synonyms == other.synonyms),
            ("program units", self.program_units == other.program_units),
            ("table extras", self.table_extras == other.table_extras),
        ]
        .into_iter()
        .find_map(|(kind, same)| (!same).then_some(kind))
    }

    /// This cut for an independent engine (memory template and its forks).
    /// The immutable definition maps stay shared. Everything that can be
    /// filled or mutated after publication is private to the result:
    /// statistics, the trigger index, parsed view and default text, and the
    /// compiled slot each program unit owns.
    pub fn forked(&self) -> Self {
        Self {
            tables: self.tables.clone(),
            views: self.views.clone(),
            sequences: self.sequences.clone(),
            partitions: self.partitions.clone(),
            namespaces: self.namespaces.clone(),
            principals: self.principals.clone(),
            grants: self.grants.clone(),
            comments: self.comments.clone(),
            synonyms: self.synonyms.clone(),
            program_units: Arc::new(
                self.program_units
                    .iter()
                    // A cloned unit starts with an empty compiled slot.
                    .map(|(key, unit)| (key.clone(), Arc::new(unit.as_ref().clone())))
                    .collect(),
            ),
            table_extras: self.table_extras.clone(),
            session_tables: self.session_tables.clone(),
            session_table_extras: self.session_table_extras.clone(),
            generation: self.generation,
            statistics: Arc::new(self.statistics.fork_snapshot()),
            unit_index: Arc::default(),
            definitions: Arc::default(),
        }
    }

    /// Fold additively created interval partitions from a newer committed
    /// state into this one (C3). Lazy partition creation commits outside the
    /// user transaction by design, so a transaction pin cannot include
    /// partitions it caused to exist. Partition ids are never reused and
    /// creation is additive-only, which makes merging entries present in
    /// `live` but absent here sound: it can never import a destructive
    /// change, and dropped partitions remain visible in the pin for the
    /// transaction's lifetime. Returns None when nothing changed.
    pub fn merge_additive_partitions(&self, live: &CatalogState) -> Option<CatalogState> {
        // Most statements pin the same immutable directory. Only compare
        // membership after a catalog publication changed that directory.
        if Arc::ptr_eq(&self.partitions, &live.partitions) {
            return None;
        }
        let mut additions = Vec::new();
        for (table_id, parts) in live.partitions.iter() {
            let existing: std::collections::HashSet<_> = self
                .partitions
                .get(table_id)
                .into_iter()
                .flatten()
                .map(|part| part.id)
                .collect();
            for part in parts {
                if !existing.contains(&part.id) {
                    additions.push((*table_id, part));
                }
            }
        }
        if additions.is_empty() {
            return None;
        }
        let mut merged = (*self.partitions).clone();
        for (table_id, part) in additions {
            merged.entry(table_id).or_default().push(part.clone());
        }
        for parts in merged.values_mut() {
            parts.sort_by(PartitionMeta::cmp_scan_order);
        }
        Some(CatalogState {
            tables: self.tables.clone(),
            views: self.views.clone(),
            sequences: self.sequences.clone(),
            partitions: Arc::new(merged),
            namespaces: self.namespaces.clone(),
            principals: self.principals.clone(),
            grants: self.grants.clone(),
            comments: self.comments.clone(),
            synonyms: self.synonyms.clone(),
            program_units: self.program_units.clone(),
            table_extras: self.table_extras.clone(),
            session_tables: self.session_tables.clone(),
            session_table_extras: self.session_table_extras.clone(),
            generation: self.generation,
            statistics: Arc::clone(&self.statistics),
            unit_index: Arc::clone(&self.unit_index),
            definitions: Arc::clone(&self.definitions),
        })
    }

    /// Overlay a session's temporary tables on this cut. They shadow a
    /// persistent table of the same name and are looked up by their ids too.
    pub fn with_session_temporaries(
        &self,
        tables: Arc<BTreeMap<(String, String), Arc<TableDef>>>,
        extras: Arc<BTreeMap<u32, Arc<TableExtras>>>,
        generation: u64,
    ) -> CatalogState {
        CatalogState {
            tables: self.tables.clone(),
            views: self.views.clone(),
            sequences: self.sequences.clone(),
            partitions: self.partitions.clone(),
            namespaces: self.namespaces.clone(),
            principals: self.principals.clone(),
            grants: self.grants.clone(),
            comments: self.comments.clone(),
            synonyms: self.synonyms.clone(),
            program_units: self.program_units.clone(),
            table_extras: self.table_extras.clone(),
            session_tables: tables,
            session_table_extras: extras,
            generation,
            statistics: Arc::clone(&self.statistics),
            unit_index: Arc::clone(&self.unit_index),
            definitions: Arc::clone(&self.definitions),
        }
    }

    /// Whether `table_id` is one of this cut's session-local temporary tables.
    pub fn is_session_temporary(&self, table_id: u32) -> bool {
        self.session_tables
            .values()
            .any(|table| table.id == table_id)
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn table(&self, schema: &str, name: &str) -> Option<Arc<TableDef>> {
        let key: &dyn NameKey = &(schema, name);
        self.session_tables
            .get(key)
            .cloned()
            .or_else(|| self.tables.get(key).cloned())
    }

    /// The persistent table `schema.name`, ignoring any session temporary
    /// table that shadows it. Used when a new definition checks the names it
    /// takes in the shared catalog.
    pub fn persistent_table(&self, schema: &str, name: &str) -> Option<Arc<TableDef>> {
        self.tables.get(&(schema, name) as &dyn NameKey).cloned()
    }

    /// Find a table by its stable catalog identity. Physical program
    /// operators carry table ids, so execution resolves them against the
    /// pinned cut through this lookup rather than trusting a name.
    pub fn table_by_id(&self, id: u32) -> Option<Arc<TableDef>> {
        self.session_tables
            .values()
            .chain(self.tables.values())
            .find(|table| table.id == id)
            .cloned()
    }

    /// Stable user id for a registered namespace, if present.
    pub fn namespace_user_id(&self, schema: &str) -> Option<u64> {
        self.namespaces.get(schema).copied()
    }

    /// This state's objects with `live`'s users, roles and grants.
    pub fn with_security_of(&self, live: &CatalogState) -> CatalogState {
        CatalogState {
            tables: self.tables.clone(),
            views: self.views.clone(),
            sequences: self.sequences.clone(),
            partitions: self.partitions.clone(),
            namespaces: live.namespaces.clone(),
            principals: live.principals.clone(),
            grants: live.grants.clone(),
            comments: self.comments.clone(),
            synonyms: self.synonyms.clone(),
            program_units: self.program_units.clone(),
            table_extras: self.table_extras.clone(),
            session_tables: self.session_tables.clone(),
            session_table_extras: self.session_table_extras.clone(),
            generation: self.generation,
            statistics: Arc::clone(&self.statistics),
            unit_index: Arc::clone(&self.unit_index),
            definitions: Arc::clone(&self.definitions),
        }
    }

    /// The user or role record called `name`.
    pub fn principal(&self, name: &str) -> Option<crate::principal::Principal> {
        self.principals.get(name).copied()
    }

    /// Every user and role.
    pub fn principals(&self) -> impl Iterator<Item = (&str, crate::principal::Principal)> + '_ {
        self.principals.iter().map(|(name, p)| (name.as_str(), *p))
    }

    /// Every grant with whether it carries its grant or admin option.
    pub fn grants(&self) -> impl Iterator<Item = (&crate::principal::GrantKey, bool)> + '_ {
        self.grants
            .iter()
            .map(|(grant, (option, _))| (grant, *option))
    }

    /// Definition version of one grant record (0 = written before versions).
    pub fn grant_version(&self, grant: &crate::principal::GrantKey) -> Option<u64> {
        self.grants.get(grant).map(|(_, version)| *version)
    }

    /// Definition version of one comment record (0 = written before versions).
    pub fn comment_version(&self, target: &CommentTarget) -> Option<u64> {
        self.comments.get(target).map(|(_, version)| *version)
    }

    /// Every registered namespace in stable id-allocation order.
    pub fn namespaces(&self) -> Vec<(String, u64)> {
        let mut out: Vec<(String, u64)> = self
            .namespaces
            .iter()
            .map(|(name, id)| (name.clone(), *id))
            .collect();
        out.sort_by_key(|(_, id)| *id);
        out
    }

    pub fn view(&self, schema: &str, name: &str) -> Option<Arc<ViewDef>> {
        self.views.get(&(schema, name) as &dyn NameKey).cloned()
    }

    pub fn sequence(&self, schema: &str, name: &str) -> Option<Arc<SequenceDef>> {
        self.sequences.get(&(schema, name) as &dyn NameKey).cloned()
    }

    pub fn tables(&self) -> impl Iterator<Item = &Arc<TableDef>> + '_ {
        let shadowed = &self.session_tables;
        self.session_tables.values().chain(
            self.tables
                .iter()
                .filter_map(move |(key, table)| (!shadowed.contains_key(key)).then_some(table)),
        )
    }

    pub fn table_count(&self) -> usize {
        self.tables.len() + self.session_tables.len()
            - self
                .session_tables
                .keys()
                .filter(|key| self.tables.contains_key(*key))
                .count()
    }

    pub fn views(&self) -> impl Iterator<Item = &Arc<ViewDef>> + '_ {
        self.views.values()
    }

    pub fn sequences_list(&self) -> impl Iterator<Item = &Arc<SequenceDef>> + '_ {
        self.sequences.values()
    }

    pub fn partitions(&self, table_id: u32) -> &[PartitionMeta] {
        self.partitions
            .get(&table_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn find_index(&self, schema: &str, index_name: &str) -> Option<(Arc<TableDef>, IndexDef)> {
        self.tables()
            .filter(|table| table.schema == schema)
            .find_map(|table| {
                table
                    .indexes
                    .iter()
                    .find(|index| index.name == index_name)
                    .cloned()
                    .map(|index| (Arc::clone(table), index))
            })
    }

    /// Comment recorded via `COMMENT ON TABLE`, if any.
    pub fn table_comment(&self, schema: &str, table: &str) -> Option<&str> {
        self.comments
            .get(&CommentTarget::Table {
                schema: schema.to_string(),
                table: table.to_string(),
            })
            .map(|(text, _)| text.as_str())
    }

    /// Comment recorded via `COMMENT ON COLUMN`, if any.
    pub fn column_comment(&self, schema: &str, table: &str, column: &str) -> Option<&str> {
        self.comments
            .get(&CommentTarget::Column {
                schema: schema.to_string(),
                table: table.to_string(),
                column: column.to_string(),
            })
            .map(|(text, _)| text.as_str())
    }

    /// Every recorded table/view/column comment.
    pub fn comments(&self) -> impl Iterator<Item = (&CommentTarget, &str)> + '_ {
        self.comments
            .iter()
            .map(|(k, (text, _))| (k, text.as_str()))
    }

    /// Exact synonym entry in `schema`, if present.
    pub fn synonym(&self, schema: &str, name: &str) -> Option<Arc<SynonymDef>> {
        self.synonyms.get(&(schema, name) as &dyn NameKey).cloned()
    }

    /// A stored program unit of `kind`, if present.
    pub fn program_unit(
        &self,
        schema: &str,
        kind: ProgramUnitKind,
        name: &str,
    ) -> Option<Arc<ProgramUnitDef>> {
        self.program_units
            .get(&(schema.to_string(), kind, name.to_string()))
            .cloned()
    }

    /// Every stored program unit.
    pub fn program_units(&self) -> impl Iterator<Item = &Arc<ProgramUnitDef>> + '_ {
        self.program_units.values()
    }

    /// An artifact derived from this cut's program units, built at most once
    /// per set of units. One artifact type per catalog.
    pub fn unit_index<T: std::any::Any + Send + Sync>(
        &self,
        build: impl FnOnce(&Self) -> T,
    ) -> Arc<T> {
        match self
            .unit_index
            .get_or_try_init(|| Ok::<T, std::convert::Infallible>(build(self)))
        {
            Ok(index) => index,
            Err(never) => match never {},
        }
    }

    /// Parsed forms of this cut's stored view queries and column defaults.
    pub fn definitions(&self) -> &crate::creation::DefinitionCache {
        &self.definitions
    }

    /// Every registered synonym.
    pub fn synonyms(&self) -> impl Iterator<Item = &Arc<SynonymDef>> + '_ {
        self.synonyms.values()
    }

    /// Resolve a private synonym in `schema` first, falling back to `PUBLIC`.
    pub fn resolve_synonym(&self, schema: &str, name: &str) -> Option<Arc<SynonymDef>> {
        self.synonym(schema, name)
            .or_else(|| self.synonym("PUBLIC", name))
    }

    /// Follow synonym chain (private then PUBLIC) up to 8 hops to its target
    /// `(schema, name)`. Returns `None` if no synonym exists or a cycle occurs.
    pub fn resolve_synonym_target(&self, schema: &str, name: &str) -> Option<(String, String)> {
        let mut cur_schema = schema.to_string();
        let mut cur_name = name.to_string();
        let mut resolved = false;
        for _ in 0..8 {
            if let Some(syn) = self.resolve_synonym(&cur_schema, &cur_name) {
                cur_schema = syn.target_schema.clone();
                cur_name = syn.target_name.clone();
                resolved = true;
            } else {
                return resolved.then_some((cur_schema, cur_name));
            }
        }
        None
    }

    /// The object `schema.name` stands for: itself when a table, view or
    /// sequence has that name, otherwise the end of its synonym chain.
    pub fn resolve_object_name(&self, schema: &str, name: &str) -> (String, String) {
        if self.table(schema, name).is_none()
            && self.view(schema, name).is_none()
            && self.sequence(schema, name).is_none()
            && let Some(target) = self.resolve_synonym_target(schema, name)
        {
            return target;
        }
        (schema.to_string(), name.to_string())
    }

    /// Every temporary table with its commit behaviour, including this cut's
    /// session-local temporary tables.
    pub fn temporary_tables(&self) -> impl Iterator<Item = (u32, TempTableScope)> + '_ {
        self.table_extras
            .iter()
            .chain(self.session_table_extras.iter())
            .filter_map(|(id, extras)| Some((*id, extras.temporary?)))
    }

    /// Extended Oracle DDL metadata for `table_id`, if any.
    pub fn table_extras(&self, table_id: u32) -> Option<&TableExtras> {
        self.session_table_extras
            .get(&table_id)
            .or_else(|| self.table_extras.get(&table_id))
            .map(Arc::as_ref)
    }

    /// Temporary table commit scope for `table_id`, if temporary.
    pub fn temporary_scope(&self, table_id: u32) -> Option<TempTableScope> {
        self.table_extras(table_id)
            .and_then(|extras| extras.temporary)
    }

    /// Extended column metadata for `(table_id, column_name)`, if any.
    pub fn column_extras(&self, table_id: u32, column_name: &str) -> Option<&ColumnExtras> {
        self.table_extras(table_id)
            .and_then(|extras| extras.columns.get(column_name))
    }

    /// Identity column metadata for `(table_id, column_name)`, if any.
    pub fn column_identity(&self, table_id: u32, column_name: &str) -> Option<&IdentityDef> {
        self.column_extras(table_id, column_name)
            .and_then(|col| col.identity.as_ref())
    }

    /// Virtual generated column expression SQL for `(table_id, column_name)`, if any.
    pub fn column_generated_expr(&self, table_id: u32, column_name: &str) -> Option<&str> {
        self.column_extras(table_id, column_name)
            .and_then(|col| col.generated_expr_sql.as_deref())
    }

    /// Whether `(table_id, column_name)` was declared `DEFAULT ON NULL`.
    pub fn column_default_on_null(&self, table_id: u32, column_name: &str) -> bool {
        self.column_extras(table_id, column_name)
            .is_some_and(|col| col.default_on_null)
    }
}

/// The catalog publication cell (C3). The word-sized lock is held only for
/// the pointer swap or the pin clone — never across I/O, never across
/// client work. Mutation methods of the old independent-map design are gone:
/// publication is the only way catalog contents change, and publication
/// builds the next immutable state completely before swapping.
#[derive(Debug, Default, Clone)]
pub struct Catalog {
    state: Arc<RwLock<Arc<CatalogState>>>,
    /// Allocation counter for the next state's generation. Lives outside the
    /// immutable state because it must increase even across reloads that
    /// produce otherwise identical contents.
    next_generation: Arc<AtomicU64>,
}

impl Catalog {
    /// Load all committed catalog objects from partition zero.
    pub fn load(storage: &Storage) -> Result<Self, DbError> {
        let txn = storage.begin()?;
        let state = Self::read_state(&txn)?;
        txn.rollback();
        let generation = state.generation;
        Ok(Self {
            state: Arc::new(RwLock::new(Arc::new(state))),
            next_generation: Arc::new(AtomicU64::new(generation + 1)),
        })
    }

    /// Decode catalog objects visible to `txn`, including its uncommitted
    /// partition-zero writes. Copy-upgrade uses this to verify a destination
    /// before that destination is committed.
    pub fn read_state(txn: &Transaction) -> Result<CatalogState, DbError> {
        Self::load_state_checked(txn, true)
    }

    /// `base`, the cut `txn` began from, with the catalog writes `txn` has
    /// made since. Decodes those writes only, not the stored catalog.
    pub fn staged_state(
        base: &Arc<CatalogState>,
        txn: &Transaction,
    ) -> Result<Arc<CatalogState>, DbError> {
        Ok(
            match CatalogDiff::from_write_buf(&txn.context().write_buf)? {
                Some(diff) => Arc::new(diff.apply(base, base.generation)),
                None => Arc::clone(base),
            },
        )
    }

    /// Read-only inspection entry used before reporting compatibility: it
    /// decodes objects without failing the inspection on a newer header.
    pub(crate) fn read_state_for_inspection(txn: &Transaction) -> Result<CatalogState, DbError> {
        Self::load_state_checked(txn, false)
    }

    /// Read the committed catalog contents from an open partition-zero
    /// snapshot into one immutable state.
    fn load_state_checked(txn: &Transaction, check_header: bool) -> Result<CatalogState, DbError> {
        if check_header {
            // A newer major or minor version or an unknown required feature
            // fails closed before any object is decoded.
            crate::upgrade::check_header_in_txn(txn)?;
        }
        // A store without the versioned header is the legacy v1 format:
        // its table records predate the trailing field 12 and decode as
        // definition version 0. New-format records require that field so a
        // truncated encoding cannot masquerade as legacy.
        let legacy_tables = txn
            .get(0, &[crate::upgrade::tag_registry::META_CATALOG_HEADER])?
            .is_none();
        let mut tables = BTreeMap::new();
        let mut views = BTreeMap::new();
        let mut sequences = BTreeMap::new();
        let mut partitions = BTreeMap::new();
        for (_, value) in scan_prefix(txn, 0, &key_codec::meta_table_catalog_prefix())? {
            let table: TableDef = if legacy_tables {
                crate::catalog_codec::decode_table_legacy(&value)
            } else {
                crate::catalog_codec::decode_table(&value)
            }
            .map_err(|e| DbError::Storage(format!("corrupt table catalog entry: {e}")))?;
            tables.insert((table.schema.clone(), table.name.clone()), Arc::new(table));
        }
        for (_, value) in scan_prefix(txn, 0, &[META_VIEW_CATALOG])? {
            let view: ViewDef = crate::catalog_codec::decode_view(&value)
                .map_err(|e| DbError::Storage(format!("corrupt view catalog entry: {e}")))?;
            views.insert((view.schema.clone(), view.name.clone()), Arc::new(view));
        }
        for (_, value) in scan_prefix(txn, 0, &[META_SEQUENCE_CATALOG])? {
            let sequence: SequenceDef = crate::catalog_codec::decode_sequence(&value)
                .map_err(|e| DbError::Storage(format!("corrupt sequence catalog entry: {e}")))?;
            sequences.insert(
                (sequence.schema.clone(), sequence.name.clone()),
                Arc::new(sequence),
            );
        }
        for table in tables.values() {
            let parts = scan_partitions(txn, table.id)?;
            partitions.insert(table.id, parts);
        }
        let mut namespaces = BTreeMap::new();
        for (key, value) in scan_prefix(txn, 0, &[META_NAMESPACE_CATALOG])? {
            if value.len() != 8 {
                return Err(DbError::Storage("corrupt namespace catalog entry".into()));
            }
            let schema = String::from_utf8_lossy(&key[1..]).into_owned();
            let mut raw = [0u8; 8];
            raw.copy_from_slice(&value);
            namespaces.insert(schema, u64::from_be_bytes(raw));
        }
        let mut principals = BTreeMap::new();
        for (key, value) in scan_prefix(txn, 0, &[crate::principal::META_PRINCIPAL])? {
            let name = String::from_utf8_lossy(&key[1..]).into_owned();
            principals.insert(name, crate::principal::decode_principal(&value)?);
        }
        let mut grants = BTreeMap::new();
        for (key, value) in scan_prefix(txn, 0, &[crate::principal::META_GRANT])? {
            grants.insert(
                crate::principal::decode_grant_key(&key)?,
                crate::principal::decode_grant_value(&value)?,
            );
        }
        let mut comments = BTreeMap::new();
        for (key, value) in scan_prefix(txn, 0, &[META_COMMENT_CATALOG])? {
            comments.insert(decode_comment_key(&key)?, decode_comment_value(&value)?);
        }
        let mut synonyms = BTreeMap::new();
        for (key, value) in scan_prefix(txn, 0, &[META_SYNONYM_CATALOG])? {
            let syn = decode_synonym_entry(&key, &value)?;
            synonyms.insert((syn.schema.clone(), syn.name.clone()), Arc::new(syn));
        }
        let mut program_units = BTreeMap::new();
        for (key, value) in scan_prefix(txn, 0, &[META_PROGRAM_UNIT_CATALOG])? {
            let unit = decode_program_unit_entry(&key, &value)?;
            program_units.insert(
                (unit.schema.clone(), unit.kind, unit.name.clone()),
                Arc::new(unit),
            );
        }
        let mut table_extras = BTreeMap::new();
        for (key, value) in scan_prefix(txn, 0, &[META_TABLE_EXT_CATALOG])? {
            let table_id = parse_prefixed_u32_key(&key, META_TABLE_EXT_CATALOG)
                .ok_or_else(|| DbError::Storage("corrupt table extras catalog key".into()))?;
            let extras = crate::catalog_codec::decode_table_extras(&value).map_err(|e| {
                DbError::Storage(format!("corrupt table extras catalog entry: {e}"))
            })?;
            table_extras.insert(table_id, Arc::new(extras));
        }
        Ok(CatalogState {
            tables: Arc::new(tables),
            views: Arc::new(views),
            sequences: Arc::new(sequences),
            partitions: Arc::new(partitions),
            namespaces: Arc::new(namespaces),
            principals: Arc::new(principals),
            grants: Arc::new(grants),
            comments: Arc::new(comments),
            synonyms: Arc::new(synonyms),
            program_units: Arc::new(program_units),
            table_extras: Arc::new(table_extras),
            session_tables: Arc::default(),
            session_table_extras: Arc::default(),
            generation: 0,
            statistics: Arc::default(),
            unit_index: Arc::default(),
            definitions: Arc::default(),
        })
    }

    /// Initialize a catalog whose first published state is an existing
    /// immutable cut rather than a storage decode walk (M2.3). Used for
    /// memory-template children: the shared `Arc<CatalogState>` is immutable,
    /// so the child's own publication cell and generation counter are
    /// independent — a child DDL can never publish back into the template
    /// or any sibling. Only the state is shared; allocator state, dirty
    /// flags and session caches stay private to each child engine.
    pub fn from_pinned_state(state: Arc<CatalogState>) -> Self {
        let generation = state.generation;
        Self {
            state: Arc::new(RwLock::new(Arc::new(state.forked()))),
            next_generation: Arc::new(AtomicU64::new(generation + 1)),
        }
    }

    /// Pin the current immutable catalog state. This is the cheap Arc clone
    /// every planning, description and read path uses (C3): the pinned cut
    /// can never change underneath the reader, so object definitions and
    /// partition membership stay consistent with each other for the whole
    /// pinned lifetime.
    pub fn pin(&self) -> Arc<CatalogState> {
        Arc::clone(&self.state.read().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn generation(&self) -> u64 {
        self.pin().generation()
    }

    /// A unique generation token for a cut built outside publication, such as
    /// a session's temporary-table overlay. Later publications skip it, so a
    /// plan compiled on the overlay never validates against the base catalog.
    pub fn allocate_generation(&self) -> u64 {
        self.next_generation.fetch_add(1, Ordering::AcqRel)
    }

    /// Test-fixture injection: publish a new immutable state with this table
    /// added. Production publication goes through the commit-completion diff
    /// path; this exists so planner unit fixtures can build catalogs without
    /// a storage engine.
    #[doc(hidden)]
    pub fn insert_table_cache(&self, table: TableDef) {
        let current = self.pin();
        let mut tables = (*current.tables).clone();
        tables.insert((table.schema.clone(), table.name.clone()), Arc::new(table));
        let generation = self.next_generation.fetch_add(1, Ordering::AcqRel);
        *self.state.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(CatalogState {
            tables: Arc::new(tables),
            views: current.views.clone(),
            sequences: current.sequences.clone(),
            partitions: current.partitions.clone(),
            namespaces: current.namespaces.clone(),
            principals: current.principals.clone(),
            grants: current.grants.clone(),
            comments: current.comments.clone(),
            synonyms: current.synonyms.clone(),
            program_units: current.program_units.clone(),
            table_extras: current.table_extras.clone(),
            session_tables: current.session_tables.clone(),
            session_table_extras: current.session_table_extras.clone(),
            generation,
            statistics: Arc::clone(&current.statistics),
            unit_index: Arc::clone(&current.unit_index),
            definitions: Arc::default(),
        });
    }

    // ------------------------------------------------------------------
    // Read-through convenience accessors. Each pins the current state for
    // the duration of the call. Callers that need several consistent reads
    // must pin once themselves.
    // ------------------------------------------------------------------

    pub fn table(&self, schema: &str, name: &str) -> Option<Arc<TableDef>> {
        self.pin().table(schema, name)
    }

    pub fn view(&self, schema: &str, name: &str) -> Option<Arc<ViewDef>> {
        self.pin().view(schema, name)
    }

    pub fn sequence(&self, schema: &str, name: &str) -> Option<Arc<SequenceDef>> {
        self.pin().sequence(schema, name)
    }

    pub fn tables(&self) -> Vec<TableDef> {
        self.pin()
            .tables()
            .map(|table| table.as_ref().clone())
            .collect()
    }

    pub fn views(&self) -> Vec<ViewDef> {
        self.pin()
            .views()
            .map(|view| view.as_ref().clone())
            .collect()
    }

    pub fn sequences(&self) -> Vec<SequenceDef> {
        self.pin()
            .sequences_list()
            .map(|sequence| sequence.as_ref().clone())
            .collect()
    }

    pub fn partitions(&self, table_id: u32) -> Vec<PartitionMeta> {
        self.pin().partitions(table_id).to_vec()
    }

    pub fn find_index(&self, schema: &str, index_name: &str) -> Option<(TableDef, IndexDef)> {
        self.pin()
            .find_index(schema, index_name)
            .map(|(table, index)| (table.as_ref().clone(), index))
    }

    pub fn table_comment(&self, schema: &str, table: &str) -> Option<String> {
        self.pin().table_comment(schema, table).map(str::to_string)
    }

    pub fn column_comment(&self, schema: &str, table: &str, column: &str) -> Option<String> {
        self.pin()
            .column_comment(schema, table, column)
            .map(str::to_string)
    }

    pub fn synonym(&self, schema: &str, name: &str) -> Option<Arc<SynonymDef>> {
        self.pin().synonym(schema, name)
    }

    pub fn program_unit(
        &self,
        schema: &str,
        kind: ProgramUnitKind,
        name: &str,
    ) -> Option<Arc<ProgramUnitDef>> {
        self.pin().program_unit(schema, kind, name)
    }

    pub fn synonyms(&self) -> Vec<SynonymDef> {
        self.pin()
            .synonyms()
            .map(|syn| syn.as_ref().clone())
            .collect()
    }

    pub fn resolve_synonym_target(&self, schema: &str, name: &str) -> Option<(String, String)> {
        self.pin().resolve_synonym_target(schema, name)
    }

    pub fn table_extras(&self, table_id: u32) -> Option<TableExtras> {
        self.pin().table_extras(table_id).cloned()
    }
}

fn next_definition_version(version: u64) -> u64 {
    match version.saturating_add(1) {
        0 => 1,
        next => next,
    }
}

pub fn persist_table(txn: &mut Transaction, table: &TableDef) -> Result<(), DbError> {
    crate::upgrade::stamp_header_in_txn(txn)?;
    let mut record = table.clone();
    stamp_owner(txn, &record.schema, &mut record.creation)?;
    for column in &mut record.columns {
        if let Some(creation) = &mut column.default_creation {
            stamp_owner(txn, &record.schema, creation)?;
        }
    }
    for check in &mut record.checks {
        if let Some(creation) = &mut check.creation {
            stamp_owner(txn, &record.schema, creation)?;
        }
    }
    record.definition_version = next_definition_version(table.definition_version);
    record.refresh_local_dependencies();
    let payload = crate::catalog_codec::encode_table(&record);
    txn.put(0, key_codec::meta_table_catalog_key(record.id), payload);
    txn.put(
        0,
        key_codec::meta_name_index_key(&record.schema, &record.name),
        record.id.to_be_bytes().to_vec(),
    );
    Ok(())
}

/// Rewrite a table record for a change to its derived dependency edges only:
/// the definition, and so its version, is unchanged.
pub fn persist_table_dependencies(txn: &mut Transaction, table: &TableDef) {
    let mut record = table.clone();
    record.refresh_local_dependencies();
    let payload = crate::catalog_codec::encode_table(&record);
    txn.put(0, key_codec::meta_table_catalog_key(record.id), payload);
}

/// Pin the user owning `schema` into a definition context that has no owner
/// yet (G13.A). A context that has one keeps it.
fn stamp_owner(
    txn: &Transaction,
    schema: &str,
    creation: &mut crate::creation::CreationContext,
) -> Result<(), DbError> {
    if creation.owner_id != 0 {
        return Ok(());
    }
    if let Some(bytes) = txn.get(0, &crate::principal::principal_key(schema))? {
        let principal = crate::principal::decode_principal(&bytes)?;
        if principal.kind == crate::principal::PrincipalKind::User {
            creation.owner_id = principal.id;
        }
    }
    Ok(())
}

/// Give every stored definition of `schema` that has no owner id the id of the
/// user who owns the schema now (G13.A), so that running it never resolves the
/// definer by name. `state` holds the definitions as committed. Definitions are
/// unchanged otherwise, so their versions stay. Returns how many records were
/// rewritten.
pub fn assign_definition_owner(
    txn: &mut Transaction,
    state: &CatalogState,
    schema: &str,
    owner_id: u64,
) -> Result<usize, DbError> {
    fn take(creation: &mut crate::creation::CreationContext, owner_id: u64) -> bool {
        let missing = creation.owner_id == 0;
        if missing {
            creation.owner_id = owner_id;
        }
        missing
    }
    let mut written = 0;
    for table in state.tables().filter(|table| table.schema == schema) {
        let mut record = table.as_ref().clone();
        let mut changed = take(&mut record.creation, owner_id);
        for column in &mut record.columns {
            if let Some(creation) = &mut column.default_creation {
                changed |= take(creation, owner_id);
            }
        }
        for check in &mut record.checks {
            if let Some(creation) = &mut check.creation {
                changed |= take(creation, owner_id);
            }
        }
        if changed {
            let payload = crate::catalog_codec::encode_table(&record);
            txn.put(0, key_codec::meta_table_catalog_key(record.id), payload);
            written += 1;
        }
        if let Some(extras) = state.table_extras(table.id) {
            let mut extras = extras.clone();
            let mut changed = false;
            for column in extras.columns.values_mut() {
                if let Some(creation) = &mut column.generated_creation {
                    changed |= take(creation, owner_id);
                }
            }
            if changed {
                let payload = crate::catalog_codec::encode_table_extras(&extras);
                txn.put(0, table_extras_key(table.id), payload);
                written += 1;
            }
        }
    }
    for view in state.views().filter(|view| view.schema == schema) {
        let mut record = view.as_ref().clone();
        if take(&mut record.creation, owner_id) {
            let payload = crate::catalog_codec::encode_view(&record);
            txn.put(0, view_catalog_key(record.id), payload);
            written += 1;
        }
    }
    for unit in state.program_units().filter(|unit| unit.schema == schema) {
        if unit.owner_id == 0 {
            let mut record = unit.as_ref().clone();
            record.owner_id = owner_id;
            let payload = crate::catalog_codec::encode_program_unit(&record);
            let key = program_unit_catalog_key(&record.schema, record.kind, &record.name);
            txn.put(0, key, payload);
            written += 1;
        }
    }
    Ok(written)
}

/// Assign the owner id of every user-owned schema to the definitions written
/// before owner ids existed. Writes nothing when none is missing.
pub fn assign_missing_owners(storage: &Storage, state: &CatalogState) -> Result<usize, DbError> {
    let mut txn = storage.begin()?;
    let mut written = 0;
    for (name, principal) in state.principals() {
        if principal.kind == crate::principal::PrincipalKind::User {
            written += assign_definition_owner(&mut txn, state, name, principal.id)?;
        }
    }
    if written == 0 {
        txn.rollback();
    } else {
        txn.commit()?;
    }
    Ok(written)
}

pub fn delete_table_catalog_entry(txn: &mut Transaction, table: &TableDef) {
    txn.delete(0, key_codec::meta_table_catalog_key(table.id));
    txn.delete(
        0,
        key_codec::meta_name_index_key(&table.schema, &table.name),
    );
}

fn view_catalog_key(view_id: u32) -> Vec<u8> {
    let mut out = vec![META_VIEW_CATALOG];
    out.extend_from_slice(&view_id.to_be_bytes());
    out
}

pub fn persist_view(txn: &mut Transaction, view: &ViewDef) -> Result<(), DbError> {
    crate::upgrade::stamp_header_in_txn(txn)?;
    let mut record = view.clone();
    stamp_owner(txn, &record.schema, &mut record.creation)?;
    let previous = match txn.get(0, &view_catalog_key(view.id))? {
        Some(bytes) => crate::catalog_codec::decode_view(&bytes)?.definition_version,
        None => 0,
    };
    record.definition_version = next_definition_version(previous.max(view.definition_version));
    let payload = crate::catalog_codec::encode_view(&record);
    txn.put(0, view_catalog_key(record.id), payload);
    // Tables and views share Oracle's schema-object namespace. Writing the same
    // deterministic name key from either object type makes concurrent creation
    // of conflicting names collide at the commit coordinator.
    txn.put(
        0,
        key_codec::meta_name_index_key(&record.schema, &record.name),
        record.id.to_be_bytes().to_vec(),
    );
    Ok(())
}

pub fn delete_view_catalog_entry(txn: &mut Transaction, view: &ViewDef) {
    txn.delete(0, view_catalog_key(view.id));
    txn.delete(0, key_codec::meta_name_index_key(&view.schema, &view.name));
}

fn sequence_catalog_key(schema: &str, name: &str) -> Vec<u8> {
    let mut out = vec![META_SEQUENCE_CATALOG];
    out.extend_from_slice(schema.as_bytes());
    out.push(0);
    out.extend_from_slice(name.as_bytes());
    out
}

pub fn persist_sequence(txn: &mut Transaction, sequence: &SequenceDef) -> Result<(), DbError> {
    crate::upgrade::stamp_header_in_txn(txn)?;
    let mut record = sequence.clone();
    record.definition_version = next_definition_version(sequence.definition_version);
    let payload = crate::catalog_codec::encode_sequence(&record);
    txn.put(
        0,
        sequence_catalog_key(&record.schema, &record.name),
        payload,
    );
    Ok(())
}

pub fn delete_sequence_catalog_entry(txn: &mut Transaction, sequence: &SequenceDef) {
    txn.delete(0, sequence_catalog_key(&sequence.schema, &sequence.name));
    txn.delete(0, key_codec::meta_sequence_key(sequence.id));
}

pub fn read_sequence_state(txn: &Transaction, sequence_id: u32) -> Result<Option<i64>, DbError> {
    let Some(bytes) = txn.get(0, &key_codec::meta_sequence_key(sequence_id))? else {
        return Ok(None);
    };
    if bytes.len() != 8 {
        return Err(DbError::Storage("corrupt sequence state length".into()));
    }
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&bytes);
    Ok(Some(i64::from_be_bytes(raw)))
}

pub fn write_sequence_state(txn: &mut Transaction, sequence_id: u32, value: i64) {
    txn.put(
        0,
        key_codec::meta_sequence_key(sequence_id),
        value.to_be_bytes().to_vec(),
    );
}

fn comment_catalog_key(target: &CommentTarget) -> Vec<u8> {
    let mut out = vec![META_COMMENT_CATALOG];
    match target {
        CommentTarget::Table { schema, table } => {
            out.push(1);
            out.extend_from_slice(schema.as_bytes());
            out.push(0);
            out.extend_from_slice(table.as_bytes());
        }
        CommentTarget::Column {
            schema,
            table,
            column,
        } => {
            out.push(2);
            out.extend_from_slice(schema.as_bytes());
            out.push(0);
            out.extend_from_slice(table.as_bytes());
            out.push(0);
            out.extend_from_slice(column.as_bytes());
        }
    }
    out
}

fn decode_comment_key(key: &[u8]) -> Result<CommentTarget, DbError> {
    if key.len() < 3 || key[0] != META_COMMENT_CATALOG {
        return Err(DbError::Storage("malformed comment catalog key".into()));
    }
    let kind = key[1];
    let body = &key[2..];
    match kind {
        1 => {
            let nul = body
                .iter()
                .position(|b| *b == 0)
                .ok_or_else(|| DbError::Storage("malformed table comment key".into()))?;
            let schema = String::from_utf8(body[..nul].to_vec())
                .map_err(|_| DbError::Storage("invalid UTF-8 in table comment schema".into()))?;
            let table = String::from_utf8(body[nul + 1..].to_vec())
                .map_err(|_| DbError::Storage("invalid UTF-8 in table comment name".into()))?;
            Ok(CommentTarget::Table { schema, table })
        }
        2 => {
            let mut parts = body.splitn(3, |b| *b == 0);
            let Some(schema_b) = parts.next() else {
                return Err(DbError::Storage("malformed column comment key".into()));
            };
            let Some(table_b) = parts.next() else {
                return Err(DbError::Storage("malformed column comment key".into()));
            };
            let Some(col_b) = parts.next() else {
                return Err(DbError::Storage("malformed column comment key".into()));
            };
            if col_b.contains(&0) {
                return Err(DbError::Storage("malformed column comment key".into()));
            }
            let schema = String::from_utf8(schema_b.to_vec())
                .map_err(|_| DbError::Storage("invalid UTF-8 in column comment schema".into()))?;
            let table = String::from_utf8(table_b.to_vec())
                .map_err(|_| DbError::Storage("invalid UTF-8 in column comment table".into()))?;
            let column = String::from_utf8(col_b.to_vec())
                .map_err(|_| DbError::Storage("invalid UTF-8 in column comment name".into()))?;
            Ok(CommentTarget::Column {
                schema,
                table,
                column,
            })
        }
        other => Err(DbError::Storage(format!(
            "unknown comment target kind {other}"
        ))),
    }
}

/// Comment values are `[0xFF][version u64 BE][text]`. 0xFF never starts
/// UTF-8, so a bare-text record written before versions is still read.
const COMMENT_VERSIONED: u8 = 0xFF;

fn decode_comment_value(value: &[u8]) -> Result<(String, u64), DbError> {
    let corrupt = || DbError::Storage("corrupt comment catalog entry".into());
    let (version, text) = match value.split_first() {
        Some((&COMMENT_VERSIONED, rest)) => {
            let (version, text) = rest.split_first_chunk::<8>().ok_or_else(corrupt)?;
            (u64::from_be_bytes(*version), text)
        }
        _ => (0, value),
    };
    let text = String::from_utf8(text.to_vec()).map_err(|_| corrupt())?;
    Ok((text, version))
}

/// Write `comment` on `target` with the next version; empty text removes it.
fn persist_comment(
    txn: &mut Transaction,
    target: &CommentTarget,
    comment: &str,
) -> Result<(), DbError> {
    let key = comment_catalog_key(target);
    if comment.is_empty() {
        txn.delete(0, key);
        return Ok(());
    }
    let previous = match txn.get(0, &key)? {
        Some(value) => decode_comment_value(&value)?.1,
        None => 0,
    };
    let mut value = vec![COMMENT_VERSIONED];
    value.extend_from_slice(&next_definition_version(previous).to_be_bytes());
    value.extend_from_slice(comment.as_bytes());
    txn.put(0, key, value);
    Ok(())
}

pub fn persist_table_comment(
    txn: &mut Transaction,
    schema: &str,
    table: &str,
    comment: &str,
) -> Result<(), DbError> {
    let target = CommentTarget::Table {
        schema: schema.to_string(),
        table: table.to_string(),
    };
    persist_comment(txn, &target, comment)
}

pub fn persist_column_comment(
    txn: &mut Transaction,
    schema: &str,
    table: &str,
    column: &str,
    comment: &str,
) -> Result<(), DbError> {
    let target = CommentTarget::Column {
        schema: schema.to_string(),
        table: table.to_string(),
        column: column.to_string(),
    };
    persist_comment(txn, &target, comment)
}

/// The column comment visible to `txn`, uncommitted writes included.
pub fn read_column_comment(
    txn: &Transaction,
    schema: &str,
    table: &str,
    column: &str,
) -> Result<Option<String>, DbError> {
    let key = comment_catalog_key(&CommentTarget::Column {
        schema: schema.to_string(),
        table: table.to_string(),
        column: column.to_string(),
    });
    match txn.get(0, &key)? {
        Some(value) => Ok(Some(decode_comment_value(&value)?.0)),
        None => Ok(None),
    }
}

pub fn delete_table_comment(txn: &mut Transaction, schema: &str, table: &str) {
    txn.delete(
        0,
        comment_catalog_key(&CommentTarget::Table {
            schema: schema.to_string(),
            table: table.to_string(),
        }),
    );
}

pub fn delete_column_comment(txn: &mut Transaction, schema: &str, table: &str, column: &str) {
    txn.delete(
        0,
        comment_catalog_key(&CommentTarget::Column {
            schema: schema.to_string(),
            table: table.to_string(),
            column: column.to_string(),
        }),
    );
}

pub fn delete_comments_for_table(txn: &mut Transaction, table: &TableDef) {
    delete_table_comment(txn, &table.schema, &table.name);
    for column in &table.columns {
        if !column.hidden {
            delete_column_comment(txn, &table.schema, &table.name, &column.name);
        }
    }
}

fn synonym_catalog_key(schema: &str, name: &str) -> Vec<u8> {
    let mut out = vec![META_SYNONYM_CATALOG];
    out.extend_from_slice(schema.as_bytes());
    out.push(0);
    out.extend_from_slice(name.as_bytes());
    out
}

fn decode_synonym_key(key: &[u8]) -> Result<(String, String), DbError> {
    if key.is_empty() || key[0] != META_SYNONYM_CATALOG {
        return Err(DbError::Storage("malformed synonym catalog key".into()));
    }
    let body = &key[1..];
    let nul = body
        .iter()
        .position(|b| *b == 0)
        .ok_or_else(|| DbError::Storage("malformed synonym catalog key".into()))?;
    let schema = String::from_utf8(body[..nul].to_vec())
        .map_err(|_| DbError::Storage("invalid UTF-8 in synonym schema".into()))?;
    let name = String::from_utf8(body[nul + 1..].to_vec())
        .map_err(|_| DbError::Storage("invalid UTF-8 in synonym name".into()))?;
    Ok((schema, name))
}

fn decode_synonym_entry(key: &[u8], value: &[u8]) -> Result<SynonymDef, DbError> {
    let (schema, name) = decode_synonym_key(key)?;
    let nul = value
        .iter()
        .position(|b| *b == 0)
        .ok_or_else(|| DbError::Storage("malformed synonym catalog payload".into()))?;
    let target_schema = String::from_utf8(value[..nul].to_vec())
        .map_err(|_| DbError::Storage("invalid UTF-8 in synonym target schema".into()))?;
    // A record written before versions has no trailer.
    let (target_name, definition_version) = match value[nul + 1..].iter().position(|b| *b == 0) {
        Some(end) => {
            let version = value[nul + 1 + end + 1..]
                .try_into()
                .map_err(|_| DbError::Storage("malformed synonym version".into()))?;
            (&value[nul + 1..nul + 1 + end], u64::from_be_bytes(version))
        }
        None => (&value[nul + 1..], 0),
    };
    let target_name = String::from_utf8(target_name.to_vec())
        .map_err(|_| DbError::Storage("invalid UTF-8 in synonym target name".into()))?;
    Ok(SynonymDef {
        schema,
        name,
        target_schema,
        target_name,
        definition_version,
    })
}

fn program_unit_catalog_key(schema: &str, kind: ProgramUnitKind, name: &str) -> Vec<u8> {
    let mut out = vec![META_PROGRAM_UNIT_CATALOG, kind.tag()];
    out.extend_from_slice(schema.as_bytes());
    out.push(0);
    out.extend_from_slice(name.as_bytes());
    out
}

fn decode_program_unit_key(key: &[u8]) -> Result<(String, ProgramUnitKind, String), DbError> {
    let bad = || DbError::Storage("malformed program unit catalog key".into());
    if key.len() < 3 || key[0] != META_PROGRAM_UNIT_CATALOG {
        return Err(bad());
    }
    let kind = ProgramUnitKind::from_tag(key[1]).ok_or_else(bad)?;
    let body = &key[2..];
    let nul = body.iter().position(|b| *b == 0).ok_or_else(bad)?;
    let schema = String::from_utf8(body[..nul].to_vec()).map_err(|_| bad())?;
    let name = String::from_utf8(body[nul + 1..].to_vec()).map_err(|_| bad())?;
    Ok((schema, kind, name))
}

fn decode_program_unit_entry(key: &[u8], value: &[u8]) -> Result<ProgramUnitDef, DbError> {
    let (schema, kind, name) = decode_program_unit_key(key)?;
    crate::catalog_codec::decode_program_unit(value, &schema, kind, &name)
}

pub fn persist_program_unit(txn: &mut Transaction, unit: &ProgramUnitDef) -> Result<(), DbError> {
    crate::upgrade::stamp_header_in_txn(txn)?;
    let key = program_unit_catalog_key(&unit.schema, unit.kind, &unit.name);
    let previous = match txn.get(0, &key)? {
        Some(bytes) => decode_program_unit_entry(&key, &bytes)?.definition_version,
        None => 0,
    };
    let mut record = unit.clone();
    record.definition_version = next_definition_version(previous);
    let payload = crate::catalog_codec::encode_program_unit(&record);
    txn.put(0, key, payload);
    Ok(())
}

pub fn delete_program_unit(txn: &mut Transaction, schema: &str, kind: ProgramUnitKind, name: &str) {
    txn.delete(0, program_unit_catalog_key(schema, kind, name));
}

pub fn persist_synonym(txn: &mut Transaction, synonym: &SynonymDef) -> Result<(), DbError> {
    crate::upgrade::stamp_header_in_txn(txn)?;
    let key = synonym_catalog_key(&synonym.schema, &synonym.name);
    let previous = match txn.get(0, &key)? {
        Some(bytes) => decode_synonym_entry(&key, &bytes)?.definition_version,
        None => 0,
    };
    let mut payload = Vec::new();
    payload.extend_from_slice(synonym.target_schema.as_bytes());
    payload.push(0);
    payload.extend_from_slice(synonym.target_name.as_bytes());
    payload.push(0);
    payload.extend_from_slice(&next_definition_version(previous).to_be_bytes());
    txn.put(0, key, payload);
    Ok(())
}

pub fn delete_synonym_catalog_entry(txn: &mut Transaction, schema: &str, name: &str) {
    txn.delete(0, synonym_catalog_key(schema, name));
}

fn table_extras_key(table_id: u32) -> Vec<u8> {
    let mut out = vec![META_TABLE_EXT_CATALOG];
    out.extend_from_slice(&table_id.to_be_bytes());
    out
}

pub fn persist_table_extras(
    txn: &mut Transaction,
    schema: &str,
    table_id: u32,
    extras: &TableExtras,
) -> Result<(), DbError> {
    if extras.is_empty() {
        txn.delete(0, table_extras_key(table_id));
    } else {
        crate::upgrade::stamp_header_in_txn(txn)?;
        let mut record = extras.clone();
        for column in record.columns.values_mut() {
            if let Some(creation) = &mut column.generated_creation {
                stamp_owner(txn, schema, creation)?;
            }
        }
        txn.put(
            0,
            table_extras_key(table_id),
            crate::catalog_codec::encode_table_extras(&record),
        );
    }
    Ok(())
}

pub fn delete_table_extras(txn: &mut Transaction, table_id: u32) {
    txn.delete(0, table_extras_key(table_id));
}

fn counter_key(name: &str) -> Vec<u8> {
    let mut out = vec![META_COUNTER];
    out.extend_from_slice(name.as_bytes());
    out
}

/// Register a namespace inside an already-open DDL transaction. Object
/// creation in a not-yet-registered schema allocates the identity atomically
/// with the object definition itself: a rolled-back DDL retracts both, so
/// identities never burn and never exist without their object. No-op when
/// the namespace already exists.
pub fn ensure_namespace_in_txn(txn: &mut Transaction, schema: &str) -> Result<(), DbError> {
    let key = namespace_catalog_key(schema);
    if txn.get(0, &key)?.is_some() {
        return Ok(());
    }
    let ckey = counter_key("USER_ID");
    let next = match txn.get(0, &ckey)? {
        Some(bytes) if bytes.len() == 8 => {
            let mut raw = [0u8; 8];
            raw.copy_from_slice(&bytes);
            u64::from_be_bytes(raw)
                .checked_add(1)
                .ok_or_else(|| DbError::Internal("user id counter overflow".into()))?
        }
        Some(_) => return Err(DbError::Storage("corrupt user id counter".into())),
        None => 1,
    };
    txn.put(0, ckey, next.to_be_bytes().to_vec());
    txn.put(0, key, next.to_be_bytes().to_vec());
    Ok(())
}

/// The id of a namespace registered in this transaction or before it.
pub fn namespace_id_in_txn(txn: &Transaction, schema: &str) -> Result<u64, DbError> {
    txn.get(0, &namespace_catalog_key(schema))?
        .and_then(|bytes| bytes.try_into().ok())
        .map(u64::from_be_bytes)
        .ok_or_else(|| DbError::Storage("missing namespace catalog entry".into()))
}

pub fn delete_namespace_in_txn(txn: &mut Transaction, schema: &str) {
    txn.delete(0, namespace_catalog_key(schema));
}

/// An id for a role, from the counter user ids come from.
pub fn allocate_principal_id(txn: &mut Transaction) -> Result<u64, DbError> {
    let key = counter_key("USER_ID");
    let next = match txn.get(0, &key)? {
        Some(bytes) => u64::from_be_bytes(
            bytes
                .try_into()
                .map_err(|_| DbError::Storage("corrupt user id counter".into()))?,
        )
        .checked_add(1)
        .ok_or_else(|| DbError::Internal("user id counter overflow".into()))?,
        None => 1,
    };
    txn.put(0, key, next.to_be_bytes().to_vec());
    Ok(next)
}

fn namespace_catalog_key(schema: &str) -> Vec<u8> {
    let mut out = vec![META_NAMESPACE_CATALOG];
    out.extend_from_slice(schema.as_bytes());
    out
}

/// Register a namespace with a stable persisted user id, committing the
/// registration in its own retried mini-transaction — exactly like counter
/// allocation, so user rollback can never retract an identity and concurrent
/// sessions never conflict their own transactions over it. Idempotent:
/// returns the existing id when the namespace is already registered, and
/// concurrent first registrations converge through optimistic-concurrency
/// retry because the loser re-reads the winner's committed entry.
pub fn ensure_namespace_registered(
    storage: &Storage,
    catalog: &Catalog,
    schema: &str,
) -> Result<u64, DbError> {
    if let Some(id) = catalog.pin().namespace_user_id(schema) {
        return Ok(id);
    }
    commit_metadata_mutation(storage, Some(catalog), |txn| {
        let key = namespace_catalog_key(schema);
        if let Some(existing) = txn.get(0, &key)? {
            if existing.len() == 8 {
                let mut raw = [0u8; 8];
                raw.copy_from_slice(&existing);
                return Ok(u64::from_be_bytes(raw));
            }
            return Err(DbError::Storage("corrupt namespace catalog entry".into()));
        }
        // Allocate inside this same mini-transaction: the counter key write
        // is part of the commit, so a rolled-back registration can never
        // burn ids, and OCC retry re-reads the winner's allocation.
        let ckey = counter_key("USER_ID");
        let next = match txn.get(0, &ckey)? {
            Some(bytes) if bytes.len() == 8 => {
                let mut raw = [0u8; 8];
                raw.copy_from_slice(&bytes);
                u64::from_be_bytes(raw)
                    .checked_add(1)
                    .ok_or_else(|| DbError::Internal("user id counter overflow".into()))?
            }
            Some(_) => return Err(DbError::Storage("corrupt user id counter".into())),
            None => 1,
        };
        txn.put(0, ckey, next.to_be_bytes().to_vec());
        txn.put(0, key, next.to_be_bytes().to_vec());
        Ok(next)
    })
}

/// Commit a tiny metadata mutation, retrying optimistic-concurrency failures
/// internally. Allocation and sequence state are deliberately kept out of the
/// caller's transaction: rolling back user work must neither reuse already
/// handed-out values nor make unrelated sessions conflict on a shared counter.
pub fn commit_metadata_mutation<T>(
    storage: &Storage,
    catalog: Option<&Catalog>,
    mut mutate: impl FnMut(&mut Transaction) -> Result<T, DbError>,
) -> Result<T, DbError> {
    loop {
        let mut txn = storage.begin()?;
        let value = mutate(&mut txn)?;
        // Metadata mini-transactions that carry catalog-definition writes
        // (interval partition creation) publish their diff atomically with
        // the commit through the completion hook; counter allocations have
        // no definition writes and complete as before. These mutations are
        // additive metadata, never destructive — no schema generation bump.
        let completion = match catalog {
            Some(catalog) => match CatalogDiff::from_write_buf(&txn.context().write_buf)? {
                Some(diff) => {
                    let catalog = catalog.clone();
                    Some(Box::new(move || catalog.publish_diff(diff))
                        as trixdb_storage::CommitCompletion)
                }
                None => None,
            },
            None => None,
        };
        match txn.commit_with(completion) {
            Ok(_) => return Ok(value),
            Err(DbError::SerializationConflict) => {
                std::thread::yield_now();
            }
            Err(error) => return Err(error),
        }
    }
}

/// Maximum allocatable table id. Table-prefixed keys begin with a big-endian
/// u32 table id, and guard keys share partition zero with the metadata
/// keyspace (0x10..=0x1b); constraining ids to `1..=0x0fff_ffff` guarantees
/// the first key byte never collides with metadata tags. Allocation must
/// reject exhaustion explicitly — counters never wrap.
pub const MAX_TABLE_ID: u32 = 0x0fff_ffff;

/// Prefix of hidden key columns generated for function-based indexes.
pub const FUNCTION_INDEX_PREFIX: &str = "SYS_NC";

/// Atomically reserve `count` values from a persistent counter and return the
/// first reserved value. The counter write is committed in its own retried
/// mini-transaction, so independent user transactions never inherit an OCC
/// dependency on this shared allocation key.
pub fn allocate_counter_range(
    storage: &Storage,
    name: &str,
    first: u64,
    count: u64,
) -> Result<u64, DbError> {
    if count == 0 {
        return Err(DbError::Internal(format!(
            "cannot allocate zero values from counter `{name}`"
        )));
    }
    let key = counter_key(name);
    commit_metadata_mutation(storage, None, |txn| {
        let first_value = match txn.get(0, &key)? {
            Some(bytes) if bytes.len() == 8 => {
                let mut raw = [0u8; 8];
                raw.copy_from_slice(&bytes);
                u64::from_be_bytes(raw)
                    .checked_add(1)
                    .ok_or_else(|| DbError::Internal(format!("counter `{name}` overflow")))?
            }
            Some(_) => return Err(DbError::Storage(format!("corrupt counter `{name}`"))),
            None => first,
        };
        let last_value = first_value
            .checked_add(count - 1)
            .ok_or_else(|| DbError::Internal(format!("counter `{name}` overflow")))?;
        txn.put(0, key.clone(), last_value.to_be_bytes().to_vec());
        Ok(first_value)
    })
}

/// Reserve a range of hidden rowids for `table_id`, returning the first id.
/// Gaps created by rolled-back or failed inserts are intentional; durability
/// and uniqueness are the correctness requirements for these internal ids.
pub fn allocate_table_rowids(storage: &Storage, table_id: u32, count: u64) -> Result<i64, DbError> {
    let first = allocate_counter_range(storage, &format!("ROWID:{table_id}"), 1, count)?;
    let last = first
        .checked_add(count - 1)
        .ok_or_else(|| DbError::Internal("rowid counter overflow".into()))?;
    i64::try_from(last).map_err(|_| DbError::Internal("rowid counter overflow".into()))?;
    i64::try_from(first).map_err(|_| DbError::Internal("rowid counter overflow".into()))
}

fn advance_sequence_value(current: Option<i64>, sequence: &SequenceDef) -> Result<i64, DbError> {
    let mut next = match current {
        None => sequence.start,
        Some(value) => value
            .checked_add(sequence.increment)
            .ok_or_else(|| DbError::Sequence {
                name: sequence.name.clone(),
                fault: trixdb_core::SequenceFault::CounterOverflow,
            })?,
    };
    if sequence.increment > 0 {
        if let Some(max) = sequence.max_value
            && next > max
        {
            if !sequence.cycle {
                return Err(DbError::Sequence {
                    name: sequence.name.clone(),
                    fault: trixdb_core::SequenceFault::ExceedsMax,
                });
            }
            next = sequence.min_value.unwrap_or(1);
        }
        if let Some(min) = sequence.min_value
            && next < min
        {
            next = min;
        }
    } else if let Some(min) = sequence.min_value
        && next < min
    {
        if !sequence.cycle {
            return Err(DbError::Sequence {
                name: sequence.name.clone(),
                fault: trixdb_core::SequenceFault::BelowMin,
            });
        }
        next = sequence.max_value.unwrap_or(-1);
    }
    Ok(next)
}

/// Allocate the next sequence value in a committed mini-transaction. Oracle
/// sequence allocation is non-transactional: rollback and statement failure do
/// not return the value to the sequence. Concurrent allocations may conflict
/// internally at the commit coordinator, but those conflicts are retried here
/// rather than exposed as user-transaction serialization failures.
pub fn next_sequence_value_committed(
    storage: &Storage,
    sequence: &SequenceDef,
) -> Result<i64, DbError> {
    next_sequence_value_adjusted(storage, sequence, Some)
}

/// Allocate the first value of the series `offset`, `offset + increment`, ...
/// the sequence has not passed. Sessions that share the sequence under
/// different series never get the same value.
pub fn next_sequence_value_in_series(
    storage: &Storage,
    sequence: &SequenceDef,
    increment: i64,
    offset: i64,
) -> Result<i64, DbError> {
    next_sequence_value_adjusted(storage, sequence, |next| {
        let steps = next.checked_sub(offset)?.max(0);
        steps
            .checked_add(increment - 1)?
            .checked_div(increment)?
            .checked_mul(increment)?
            .checked_add(offset)
    })
}

fn next_sequence_value_adjusted(
    storage: &Storage,
    sequence: &SequenceDef,
    adjust: impl Fn(i64) -> Option<i64>,
) -> Result<i64, DbError> {
    commit_metadata_mutation(storage, None, |txn| {
        // Identity revalidation under the mini-transaction's own committed
        // read (C3 B6): mere name existence is not enough — a DROP plus
        // re-CREATE of the same name produces a new object id, and handing
        // out values through the stale reference would duplicate the new
        // sequence's sequence and resurrect the dropped one's state key.
        // Decode the live definition and require exact object identity.
        let catalog_key = sequence_catalog_key(&sequence.schema, &sequence.name);
        let live = txn
            .get(0, &catalog_key)?
            .ok_or_else(|| {
                DbError::TableNotFound(format!("sequence {}.{}", sequence.schema, sequence.name))
            })
            .and_then(|bytes| {
                crate::catalog_codec::decode_sequence(&bytes)
                    .map_err(|e| DbError::Storage(format!("corrupt sequence catalog entry: {e}")))
            })?;
        if live.id != sequence.id {
            return Err(DbError::TableNotFound(format!(
                "sequence {}.{}",
                sequence.schema, sequence.name
            )));
        }
        // Validate the allocation against any concurrent write of the catalog
        // definition itself: a DROP or REPLACE committing after this
        // snapshot must conflict the allocation rather than let it publish
        // state for a definition that no longer exists. The conflict key is
        // lock-only — it never creates a version of its own.
        txn.context_mut()
            .conflict_keys
            .push((0, catalog_key.into()));
        let next = advance_sequence_value(read_sequence_state(txn, sequence.id)?, sequence)?;
        let next = adjust(next).ok_or_else(|| DbError::Sequence {
            name: sequence.name.clone(),
            fault: trixdb_core::SequenceFault::CounterOverflow,
        })?;
        write_sequence_state(txn, sequence.id, next);
        Ok(next)
    })
}

/// Allocate the next value of a sequence created by this transaction, which no
/// other transaction can see yet.
pub fn next_sequence_value_in_txn(
    txn: &mut Transaction,
    sequence: &SequenceDef,
) -> Result<i64, DbError> {
    let next = advance_sequence_value(read_sequence_state(txn, sequence.id)?, sequence)?;
    write_sequence_state(txn, sequence.id, next);
    Ok(next)
}

/// Make `sequence` continue after `value` if it has not passed it already.
pub fn advance_sequence_past(
    storage: &Storage,
    sequence: &SequenceDef,
    value: i64,
) -> Result<(), DbError> {
    let (_, state) = storage.committed_get(0, &key_codec::meta_sequence_key(sequence.id))?;
    let passed = state
        .and_then(|bytes| bytes.try_into().ok().map(i64::from_be_bytes))
        .is_some_and(|current| current >= value);
    if passed {
        return Ok(());
    }
    commit_metadata_mutation(storage, None, |txn| {
        if read_sequence_state(txn, sequence.id)?.is_none_or(|current| current < value) {
            write_sequence_state(txn, sequence.id, value);
        }
        Ok(())
    })
}

/// Namespace guard for an interval bucket. Concurrent creators write the same
/// deterministic key, so exactly one metadata mini-transaction can win; losers
/// retry on a fresh snapshot and use the winner's partition. Unlike the
/// partition-id counter, this key is part of the metadata transaction and is
/// removed when the partition is dropped.
pub fn partition_bucket_key(table_id: u32, low_bound: i64, high_bound: i64) -> Vec<u8> {
    let mut out = vec![META_PARTITION_BUCKET];
    out.extend_from_slice(&table_id.to_be_bytes());
    out.extend_from_slice(&low_bound.to_be_bytes());
    out.extend_from_slice(&high_bound.to_be_bytes());
    out
}

pub fn write_partition_bucket_guard(
    txn: &mut Transaction,
    table_id: u32,
    partition: &PartitionMeta,
) {
    if let Some((low_bound, high_bound)) = partition.timestamp_bounds() {
        txn.put(
            0,
            partition_bucket_key(table_id, low_bound, high_bound),
            partition.id.to_be_bytes().to_vec(),
        );
    }
}

pub fn delete_partition_bucket_guard(
    txn: &mut Transaction,
    table_id: u32,
    partition: &PartitionMeta,
) {
    if let Some((low_bound, high_bound)) = partition.timestamp_bounds() {
        txn.delete(0, partition_bucket_key(table_id, low_bound, high_bound));
    }
}

/// One staged catalog mutation decoded from a transaction's write buffer
/// (C3). Diff construction is fallible and happens before commit; applying
/// the diff inside the publication completion is infallible.
#[derive(Debug)]
pub enum CatalogDiffOp {
    PutNamespace(String, u64),
    DropNamespace(String),
    PutPrincipal(String, crate::principal::Principal),
    DropPrincipal(String),
    PutGrant(crate::principal::GrantKey, bool, u64),
    DropGrant(crate::principal::GrantKey),
    PutTable(Arc<TableDef>),
    DropTable(u32),
    PutView(Arc<ViewDef>),
    DropView(u32),
    PutSequence(Arc<SequenceDef>),
    DropSequence(String, String),
    PutPartition(u32, PartitionMeta),
    DropPartition(u32, u64),
    PutComment(CommentTarget, String, u64),
    DropComment(CommentTarget),
    PutSynonym(Arc<SynonymDef>),
    DropSynonym(String, String),
    PutProgramUnit(Arc<ProgramUnitDef>),
    DropProgramUnit(String, ProgramUnitKind, String),
    PutTableExtras(u32, Arc<TableExtras>),
    DropTableExtras(u32),
}

/// Decoded catalog diff of one transaction. Empty diffs carry no publication
/// work — pure DML commits never build one.
#[derive(Debug, Default)]
pub struct CatalogDiff {
    ops: Vec<CatalogDiffOp>,
}

fn parse_prefixed_u32_key(key: &[u8], tag: u8) -> Option<u32> {
    if key.len() == 5 && key[0] == tag {
        Some(u32::from_be_bytes([key[1], key[2], key[3], key[4]]))
    } else {
        None
    }
}

impl CatalogDiff {
    /// Whether this diff changes object definitions or names that compiled
    /// plans depend on. Security, namespace and comment metadata are read live
    /// by authorization and dictionary presentation and must not invalidate a
    /// shared prepared handle when only grants change.
    pub fn affects_plans(&self) -> bool {
        self.ops.iter().any(|op| {
            !matches!(
                op,
                CatalogDiffOp::PutNamespace(..)
                    | CatalogDiffOp::DropNamespace(..)
                    | CatalogDiffOp::PutPrincipal(..)
                    | CatalogDiffOp::DropPrincipal(..)
                    | CatalogDiffOp::PutGrant(..)
                    | CatalogDiffOp::DropGrant(..)
                    | CatalogDiffOp::PutComment(..)
                    | CatalogDiffOp::DropComment(..)
                    // Interval buckets are resolved at execution against the
                    // current directory. A new bucket does not change the
                    // table definition or a prepared program's bindings.
                    | CatalogDiffOp::PutPartition(..)
            )
        })
    }

    /// Decode the catalog-definition writes out of a transaction write
    /// buffer. Keys outside the definition keyspaces — the redundant name
    /// index, sequence runtime values, two-phase WAL, uniqueness guards,
    /// counters — are not catalog state and are ignored here; their presence
    /// never makes a commit catalog-bearing.
    pub fn from_write_buf(
        write_buf: &trixdb_storage::PartitionWriteOverlay,
    ) -> Result<Option<CatalogDiff>, DbError> {
        let mut diff = CatalogDiff::default();
        let Some(part0) = write_buf.get(&0) else {
            return Ok(None);
        };
        for (key, op) in part0 {
            let tag = key[0];
            if tag == key_codec::META_TABLE_CATALOG {
                let id = parse_prefixed_u32_key(key, tag)
                    .ok_or_else(|| DbError::Storage("malformed table catalog key".into()))?;
                match op {
                    trixdb_storage::WriteOp::Put(payload) => {
                        let table = crate::catalog_codec::decode_table(payload)
                            .map_err(|e| DbError::Storage(format!("staged table decode: {e}")))?;
                        diff.ops.push(CatalogDiffOp::PutTable(Arc::new(table)));
                    }
                    trixdb_storage::WriteOp::Delete => diff.ops.push(CatalogDiffOp::DropTable(id)),
                }
            } else if tag == META_VIEW_CATALOG {
                let id = parse_prefixed_u32_key(key, tag)
                    .ok_or_else(|| DbError::Storage("malformed view catalog key".into()))?;
                match op {
                    trixdb_storage::WriteOp::Put(payload) => {
                        let view = crate::catalog_codec::decode_view(payload)
                            .map_err(|e| DbError::Storage(format!("staged view decode: {e}")))?;
                        diff.ops.push(CatalogDiffOp::PutView(Arc::new(view)));
                    }
                    trixdb_storage::WriteOp::Delete => diff.ops.push(CatalogDiffOp::DropView(id)),
                }
            } else if tag == META_SEQUENCE_CATALOG {
                // Key layout: tag, schema bytes, NUL, name bytes.
                let body = &key[1..];
                let nul = body
                    .iter()
                    .position(|b| *b == 0)
                    .ok_or_else(|| DbError::Storage("malformed sequence catalog key".into()))?;
                let schema = String::from_utf8_lossy(&body[..nul]).into_owned();
                let name = String::from_utf8_lossy(&body[nul + 1..]).into_owned();
                match op {
                    trixdb_storage::WriteOp::Put(payload) => {
                        let sequence =
                            crate::catalog_codec::decode_sequence(payload).map_err(|e| {
                                DbError::Storage(format!("staged sequence decode: {e}"))
                            })?;
                        diff.ops
                            .push(CatalogDiffOp::PutSequence(Arc::new(sequence)));
                    }
                    trixdb_storage::WriteOp::Delete => {
                        diff.ops.push(CatalogDiffOp::DropSequence(schema, name));
                    }
                }
            } else if tag == META_NAMESPACE_CATALOG {
                let schema = String::from_utf8_lossy(&key[1..]).into_owned();
                match op {
                    trixdb_storage::WriteOp::Put(payload) => {
                        if payload.len() != 8 {
                            return Err(DbError::Storage(
                                "malformed namespace catalog payload".into(),
                            ));
                        }
                        let mut raw = [0u8; 8];
                        raw.copy_from_slice(payload);
                        diff.ops
                            .push(CatalogDiffOp::PutNamespace(schema, u64::from_be_bytes(raw)));
                    }
                    trixdb_storage::WriteOp::Delete => {
                        diff.ops.push(CatalogDiffOp::DropNamespace(schema));
                    }
                }
            } else if tag == crate::principal::META_PRINCIPAL {
                let name = String::from_utf8_lossy(&key[1..]).into_owned();
                diff.ops.push(match op {
                    trixdb_storage::WriteOp::Put(payload) => CatalogDiffOp::PutPrincipal(
                        name,
                        crate::principal::decode_principal(payload)?,
                    ),
                    trixdb_storage::WriteOp::Delete => CatalogDiffOp::DropPrincipal(name),
                });
            } else if tag == crate::principal::META_GRANT {
                let grant = crate::principal::decode_grant_key(key)?;
                diff.ops.push(match op {
                    trixdb_storage::WriteOp::Put(payload) => {
                        let (option, version) = crate::principal::decode_grant_value(payload)?;
                        CatalogDiffOp::PutGrant(grant, option, version)
                    }
                    trixdb_storage::WriteOp::Delete => CatalogDiffOp::DropGrant(grant),
                });
            } else if tag == key_codec::META_PARTITION && key.len() == 13 {
                let table_id = u32::from_be_bytes([key[1], key[2], key[3], key[4]]);
                let partition_id = u64::from_be_bytes([
                    key[5], key[6], key[7], key[8], key[9], key[10], key[11], key[12],
                ]);
                match op {
                    trixdb_storage::WriteOp::Put(payload) => {
                        let meta =
                            crate::catalog_codec::decode_partition_meta(payload).map_err(|e| {
                                DbError::Storage(format!("staged partition decode: {e}"))
                            })?;
                        diff.ops.push(CatalogDiffOp::PutPartition(table_id, meta));
                    }
                    trixdb_storage::WriteOp::Delete => {
                        diff.ops
                            .push(CatalogDiffOp::DropPartition(table_id, partition_id));
                    }
                }
            } else if tag == META_COMMENT_CATALOG {
                let target = decode_comment_key(key)?;
                match op {
                    trixdb_storage::WriteOp::Put(payload) => {
                        let (text, version) = decode_comment_value(payload)?;
                        diff.ops
                            .push(CatalogDiffOp::PutComment(target, text, version));
                    }
                    trixdb_storage::WriteOp::Delete => {
                        diff.ops.push(CatalogDiffOp::DropComment(target));
                    }
                }
            } else if tag == META_SYNONYM_CATALOG {
                let (schema, name) = decode_synonym_key(key)?;
                match op {
                    trixdb_storage::WriteOp::Put(payload) => {
                        let syn = decode_synonym_entry(key, payload)?;
                        diff.ops.push(CatalogDiffOp::PutSynonym(Arc::new(syn)));
                    }
                    trixdb_storage::WriteOp::Delete => {
                        diff.ops.push(CatalogDiffOp::DropSynonym(schema, name));
                    }
                }
            } else if tag == META_PROGRAM_UNIT_CATALOG {
                let (schema, kind, name) = decode_program_unit_key(key)?;
                match op {
                    trixdb_storage::WriteOp::Put(payload) => {
                        let unit = decode_program_unit_entry(key, payload)?;
                        diff.ops.push(CatalogDiffOp::PutProgramUnit(Arc::new(unit)));
                    }
                    trixdb_storage::WriteOp::Delete => {
                        diff.ops
                            .push(CatalogDiffOp::DropProgramUnit(schema, kind, name));
                    }
                }
            } else if tag == META_TABLE_EXT_CATALOG {
                let table_id = parse_prefixed_u32_key(key, tag)
                    .ok_or_else(|| DbError::Storage("malformed table extras catalog key".into()))?;
                match op {
                    trixdb_storage::WriteOp::Put(payload) => {
                        let extras =
                            crate::catalog_codec::decode_table_extras(payload).map_err(|e| {
                                DbError::Storage(format!("staged table extras decode: {e}"))
                            })?;
                        diff.ops
                            .push(CatalogDiffOp::PutTableExtras(table_id, Arc::new(extras)));
                    }
                    trixdb_storage::WriteOp::Delete => {
                        diff.ops.push(CatalogDiffOp::DropTableExtras(table_id));
                    }
                }
            }
        }
        if diff.ops.is_empty() {
            Ok(None)
        } else {
            Ok(Some(diff))
        }
    }

    /// Apply onto a base state, producing the next immutable state. Purely
    /// structural and infallible: unknown ids are no-ops because object
    /// identity, not position, decides every operation.
    fn apply(&self, base: &CatalogState, generation: u64) -> CatalogState {
        let mut tables = base.tables.clone();
        let mut views = base.views.clone();
        let mut sequences = base.sequences.clone();
        let mut partitions = base.partitions.clone();
        let mut namespaces = base.namespaces.clone();
        let mut principals = base.principals.clone();
        let mut grants = base.grants.clone();
        let mut comments = base.comments.clone();
        let mut synonyms = base.synonyms.clone();
        let mut program_units = base.program_units.clone();
        let mut table_extras = base.table_extras.clone();
        for op in &self.ops {
            match op {
                CatalogDiffOp::PutTable(table) => {
                    // On RENAME TABLE, the same table_id now lives under a new
                    // (schema, name) key; remove any stale key with matching id.
                    let stale = tables
                        .iter()
                        .find(|(k, t)| {
                            t.id == table.id && (k.0 != table.schema || k.1 != table.name)
                        })
                        .map(|(k, _)| k.clone());
                    if let Some(stale_key) = stale {
                        Arc::make_mut(&mut tables).remove(&stale_key);
                    }
                    Arc::make_mut(&mut tables)
                        .insert((table.schema.clone(), table.name.clone()), table.clone());
                }
                CatalogDiffOp::DropTable(id) => {
                    let key = tables
                        .iter()
                        .find(|(_, t)| t.id == *id)
                        .map(|(k, _)| k.clone());
                    if let Some(key) = key {
                        Arc::make_mut(&mut tables).remove(&key);
                    }
                    Arc::make_mut(&mut partitions).remove(id);
                }
                CatalogDiffOp::PutView(view) => {
                    Arc::make_mut(&mut views)
                        .insert((view.schema.clone(), view.name.clone()), view.clone());
                }
                CatalogDiffOp::DropView(id) => {
                    let key = views
                        .iter()
                        .find(|(_, v)| v.id == *id)
                        .map(|(k, _)| k.clone());
                    if let Some(key) = key {
                        Arc::make_mut(&mut views).remove(&key);
                    }
                }
                CatalogDiffOp::PutSequence(sequence) => {
                    Arc::make_mut(&mut sequences).insert(
                        (sequence.schema.clone(), sequence.name.clone()),
                        sequence.clone(),
                    );
                }
                CatalogDiffOp::DropSequence(schema, name) => {
                    Arc::make_mut(&mut sequences).remove(&(schema.clone(), name.clone()));
                }
                CatalogDiffOp::PutPartition(table_id, meta) => {
                    let entry = Arc::make_mut(&mut partitions).entry(*table_id).or_default();
                    if let Some(pos) = entry.iter().position(|p| p.id == meta.id) {
                        entry.remove(pos);
                    }
                    let pos = entry
                        .binary_search_by(|part| part.cmp_scan_order(meta))
                        .unwrap_or_else(|pos| pos);
                    entry.insert(pos, meta.clone());
                }
                CatalogDiffOp::DropPartition(table_id, partition_id) => {
                    if let Some(entry) = Arc::make_mut(&mut partitions).get_mut(table_id) {
                        entry.retain(|p| p.id != *partition_id);
                        if entry.is_empty() {
                            Arc::make_mut(&mut partitions).remove(table_id);
                        }
                    }
                }
                CatalogDiffOp::PutNamespace(schema, user_id) => {
                    Arc::make_mut(&mut namespaces).insert(schema.clone(), *user_id);
                }
                CatalogDiffOp::DropNamespace(schema) => {
                    Arc::make_mut(&mut namespaces).remove(schema);
                }
                CatalogDiffOp::PutPrincipal(name, principal) => {
                    Arc::make_mut(&mut principals).insert(name.clone(), *principal);
                }
                CatalogDiffOp::DropPrincipal(name) => {
                    Arc::make_mut(&mut principals).remove(name);
                }
                CatalogDiffOp::PutGrant(grant, option, version) => {
                    Arc::make_mut(&mut grants).insert(grant.clone(), (*option, *version));
                }
                CatalogDiffOp::DropGrant(grant) => {
                    Arc::make_mut(&mut grants).remove(grant);
                }
                CatalogDiffOp::PutComment(target, text, version) => {
                    Arc::make_mut(&mut comments).insert(target.clone(), (text.clone(), *version));
                }
                CatalogDiffOp::DropComment(target) => {
                    Arc::make_mut(&mut comments).remove(target);
                }
                CatalogDiffOp::PutSynonym(syn) => {
                    Arc::make_mut(&mut synonyms)
                        .insert((syn.schema.clone(), syn.name.clone()), syn.clone());
                }
                CatalogDiffOp::DropSynonym(schema, name) => {
                    Arc::make_mut(&mut synonyms).remove(&(schema.clone(), name.clone()));
                }
                CatalogDiffOp::PutProgramUnit(unit) => {
                    Arc::make_mut(&mut program_units).insert(
                        (unit.schema.clone(), unit.kind, unit.name.clone()),
                        unit.clone(),
                    );
                }
                CatalogDiffOp::DropProgramUnit(schema, kind, name) => {
                    Arc::make_mut(&mut program_units).remove(&(
                        schema.clone(),
                        *kind,
                        name.clone(),
                    ));
                }
                CatalogDiffOp::PutTableExtras(table_id, extras) => {
                    Arc::make_mut(&mut table_extras).insert(*table_id, extras.clone());
                }
                CatalogDiffOp::DropTableExtras(table_id) => {
                    Arc::make_mut(&mut table_extras).remove(table_id);
                }
            }
        }
        let unit_index = if Arc::ptr_eq(&program_units, &base.program_units) {
            Arc::clone(&base.unit_index)
        } else {
            Arc::default()
        };
        let definitions = if Arc::ptr_eq(&tables, &base.tables)
            && Arc::ptr_eq(&views, &base.views)
            && Arc::ptr_eq(&table_extras, &base.table_extras)
        {
            Arc::clone(&base.definitions)
        } else {
            Arc::default()
        };
        CatalogState {
            tables,
            views,
            sequences,
            partitions,
            namespaces,
            principals,
            grants,
            comments,
            synonyms,
            program_units,
            table_extras,
            session_tables: base.session_tables.clone(),
            session_table_extras: base.session_table_extras.clone(),
            generation,
            statistics: Arc::clone(&base.statistics),
            unit_index,
            definitions,
        }
    }
}

impl Catalog {
    /// Publish a prebuilt diff atomically with its commit (C3). Runs inside
    /// the coordinator's publication critical section: applies the diff onto
    /// whatever state is current — never a stale prebuild — assigns the next
    /// generation and swaps the cell in one infallible step.
    pub fn publish_diff(&self, diff: CatalogDiff) {
        let mut cell = self.state.write().unwrap_or_else(|e| e.into_inner());
        let generation = if diff.affects_plans() {
            self.next_generation.fetch_add(1, Ordering::AcqRel)
        } else {
            cell.generation
        };
        let next = diff.apply(&cell, generation);
        *cell = Arc::new(next);
    }
}

pub fn scan_partitions(txn: &Transaction, table_id: u32) -> Result<Vec<PartitionMeta>, DbError> {
    let rows = scan_prefix(txn, 0, &key_codec::meta_partition_prefix(table_id))?;
    let mut out: Vec<PartitionMeta> = Vec::with_capacity(rows.len());
    for (_, value) in rows {
        out.push(crate::catalog_codec::decode_partition_meta(&value)?);
    }
    out.sort_by(PartitionMeta::cmp_scan_order);
    Ok(out)
}

/// Read partition metadata using the catalog cache as the committed-current
/// base and overlay entries visible only in the current transaction. This
/// preserves read-your-own-writes for lazily created interval partitions while
/// ensuring partition drops performed by retention/DDL are namespace changes
/// visible to subsequent statements even in an older row snapshot.
pub fn scan_partitions_visible<'a>(
    txn: &Transaction,
    catalog: &'a CatalogState,
    table_id: u32,
) -> Result<std::borrow::Cow<'a, [PartitionMeta]>, DbError> {
    let committed = catalog.partitions(table_id);
    let Some(writes) = txn.context().write_buf.get(&0) else {
        return Ok(committed.into());
    };
    let prefix = key_codec::meta_partition_prefix(table_id);
    let mut own = writes
        .range(prefix.clone()..)
        .take_while(|(key, _)| key.starts_with(&prefix))
        .filter_map(|(_, op)| match op {
            trixdb_storage::WriteOp::Put(value) => Some(value),
            trixdb_storage::WriteOp::Delete => None,
        })
        .peekable();
    if own.peek().is_none() {
        return Ok(committed.into());
    }
    // The catalog is the committed-current namespace. Only our own puts can
    // add entries absent from it; reading the old snapshot would reintroduce
    // retired partitions and needlessly scan every persisted descriptor.
    let mut parts: BTreeMap<_, _> = committed.iter().cloned().map(|p| (p.id, p)).collect();
    for value in own {
        let part = crate::catalog_codec::decode_partition_meta(value)?;
        parts.entry(part.id).or_insert(part);
    }
    let mut out: Vec<_> = parts.into_values().collect();
    out.sort_by(PartitionMeta::cmp_scan_order);
    Ok(out.into())
}

pub fn persist_partition(
    txn: &mut Transaction,
    table_id: u32,
    partition: &PartitionMeta,
) -> Result<(), DbError> {
    let payload = crate::catalog_codec::encode_partition_meta(partition);
    txn.put(
        0,
        key_codec::meta_partition_key(table_id, partition.id),
        payload,
    );
    Ok(())
}

pub fn delete_partition_metadata(txn: &mut Transaction, table_id: u32, partition_id: u64) {
    txn.delete(0, key_codec::meta_partition_key(table_id, partition_id));
}

pub type ScanEntry = (Vec<u8>, Vec<u8>);

/// Scan all keys beginning with `prefix`. The end key is the smallest strict
/// byte-string successor; for a prefix of only `0xff` bytes an oversized end
/// key is used, which is sufficient for finite engine metadata keys.
pub fn scan_prefix(
    txn: &Transaction,
    partition: u64,
    prefix: &[u8],
) -> Result<Vec<ScanEntry>, DbError> {
    let end = prefix_successor(prefix).unwrap_or_else(|| {
        let mut end = prefix.to_vec();
        end.push(0xff);
        end
    });
    txn.scan(partition, prefix, &end)
}

pub fn prefix_successor(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut out = prefix.to_vec();
    while let Some(last) = out.last_mut() {
        if *last == 0xff {
            out.pop();
        } else {
            *last += 1;
            return Some(out);
        }
    }
    None
}

#[cfg(test)]
mod shared_maps {
    use super::*;

    /// Deriving a security view or cloning a state copies no map: every map is
    /// shared with the published state, whatever principals exist.
    #[test]
    fn security_views_and_clones_share_the_published_maps() {
        let mut live = CatalogState::default();
        Arc::make_mut(&mut live.principals).insert(
            "BOB".into(),
            crate::principal::Principal {
                id: 1,
                kind: crate::principal::PrincipalKind::User,
                definition_version: 1,
            },
        );
        live.generation = 7;
        let cut = CatalogState {
            generation: 3,
            ..CatalogState::default()
        };
        let view = cut.with_security_of(&live);
        assert!(Arc::ptr_eq(&view.principals, &live.principals));
        assert!(Arc::ptr_eq(&view.grants, &live.grants));
        assert!(Arc::ptr_eq(&view.namespaces, &live.namespaces));
        assert!(Arc::ptr_eq(&view.tables, &cut.tables));
        assert!(Arc::ptr_eq(&view.program_units, &cut.program_units));
        let copy = live.clone();
        assert!(Arc::ptr_eq(&copy.principals, &live.principals));
        assert!(Arc::ptr_eq(&copy.tables, &live.tables));
    }
}

/// Byte fixtures of persisted records, written out by hand so that they do not
/// follow the encoders (G11.A).
#[cfg(test)]
mod record_fixtures {
    use super::*;
    use crate::catalog_codec::{decode_column, decode_program_unit, decode_sequence, decode_view};
    use trixdb_core::{Domain, DomainProvenance, Value};

    /// A column as the interrupted format wrote it: tag 7 declaration, no
    /// typed domain.
    const COLUMN_TAG7: &[u8] = b"\x01\x00\x00\x00\x01N\
        \x02\x00\x00\x00\x01\x02\
        \x03\x00\x00\x00\x01\x01\
        \x04\x00\x00\x00\x01\x00\
        \x07\x00\x00\x00\x07tinyint";

    const VIEW: &[u8] = b"\x01\x02\
        \x01\x00\x00\x00\x04\x00\x00\x00\x09\
        \x02\x00\x00\x00\x01S\
        \x03\x00\x00\x00\x01V\
        \x04\x00\x00\x00\x08SELECT 1\
        \x05\x00\x00\x00\x04\x00\x00\x00\x00\
        \x06\x00\x00\x00\x12\x01\x00\x00\x00\x01\x01\x02\x00\x00\x00\x01S\x03\x00\x00\x00\x01\x01";

    const SEQUENCE: &[u8] = b"\x01\x03\
        \x01\x00\x00\x00\x04\x00\x00\x00\x03\
        \x02\x00\x00\x00\x01S\
        \x03\x00\x00\x00\x01Q\
        \x04\x00\x00\x00\x08\x00\x00\x00\x00\x00\x00\x00\x05\
        \x05\x00\x00\x00\x08\x00\x00\x00\x00\x00\x00\x00\x02\
        \x08\x00\x00\x00\x01\x00";

    const PROGRAM_UNIT: &[u8] = b"TXPU\x01\
        \x01\x00\x00\x00\x12\x01\x00\x00\x00\x01\x01\x02\x00\x00\x00\x01S\x03\x00\x00\x00\x01\x01\
        \x02\x00\x00\x00\x01\x01\
        \x03\x00\x00\x00\x08\x00\x00\x00\x00\x00\x00\x00\x2a\
        \x04\x00\x00\x00\x03src";

    /// Row `(1, 'a', NULL)` in both row formats.
    const ROW_V1: &[u8] = b"\x01\x03\x02\x02\x05\x01a\x00";
    const ROW_V2: &[u8] = b"\x02\x03\x00\
        \x00\x00\x00\x00\x02\x00\x00\x00\x05\x00\x00\x00\x06\x00\x00\x00\
        \x02\x02\x05\x01a\x00";

    #[test]
    fn tagged_records_decode_from_fixed_bytes() {
        let column = decode_column(COLUMN_TAG7).unwrap();
        assert_eq!(column.domain, Domain::signed(8).unwrap());
        assert_eq!(column.domain_provenance, DomainProvenance::Declaration);

        let view = decode_view(VIEW).unwrap();
        assert_eq!((view.id, view.query_sql.as_str()), (9, "SELECT 1"));
        assert_eq!(view.definition_version, 0);

        let sequence = decode_sequence(SEQUENCE).unwrap();
        assert_eq!((sequence.id, sequence.start, sequence.increment), (3, 5, 2));
        assert_eq!(sequence.definition_version, 0);

        let unit = decode_program_unit(PROGRAM_UNIT, "S", ProgramUnitKind::Procedure, "P").unwrap();
        assert_eq!((unit.owner_id, unit.source.as_str()), (42, "src"));
        let legacy = decode_program_unit(b"src", "S", ProgramUnitKind::Procedure, "P").unwrap();
        assert_eq!((legacy.owner_id, legacy.definition_version), (0, 0));

        for row in [ROW_V1, ROW_V2] {
            assert_eq!(
                key_codec::decode_row(row).unwrap(),
                vec![Value::Int64(1), Value::Varchar("a".into()), Value::Null]
            );
        }
    }

    #[test]
    fn plain_records_decode_with_and_without_a_version() {
        let synonym = decode_synonym_entry(b"\x20S\x00N", b"T\x00U").unwrap();
        assert_eq!(
            (synonym.target_name.as_str(), synonym.definition_version),
            ("U", 0)
        );
        let synonym =
            decode_synonym_entry(b"\x20S\x00N", b"T\x00U\x00\x00\x00\x00\x00\x00\x00\x00\x02")
                .unwrap();
        assert_eq!(
            (synonym.target_name.as_str(), synonym.definition_version),
            ("U", 2)
        );

        let principal =
            crate::principal::decode_principal(b"\x01\x00\x00\x00\x00\x00\x00\x00\x07").unwrap();
        assert_eq!((principal.id, principal.definition_version), (7, 0));
        assert!(crate::principal::decode_principal(b"\x01\x00\x00").is_err());

        let grant = crate::principal::decode_grant_key(
            b"\x1d\x00\x00\x00\x00\x00\x00\x00\x07\xff\xff\xff\xff\xff\xff\xff\xff\x01CREATE TABLE",
        )
        .unwrap();
        assert_eq!(grant.grantee, 7);
        assert_eq!(
            crate::principal::decode_grant_value(b"\x01").unwrap(),
            (true, 0)
        );

        assert_eq!(decode_comment_value(b"hello").unwrap(), ("hello".into(), 0));
        assert_eq!(
            decode_comment_value(b"\xff\x00\x00\x00\x00\x00\x00\x00\x03hi").unwrap(),
            ("hi".into(), 3)
        );
    }
}

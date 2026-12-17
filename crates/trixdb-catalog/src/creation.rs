//! Creation contexts and persisted executable definition metadata (T3, T5, G13).
//!
//! Which setting of a stored definition comes from where, following Oracle and
//! MySQL:
//!
//! - creation-captured: the SQL language (with its empty-string rule) and, for
//!   views, defaults and checks, the schema unqualified names resolve in;
//! - creation-captured for expressions whose value is stored or constrains
//!   stored data (checks, generated columns, expression indexes): date and
//!   timestamp formats and time zone, so the writer cannot change the result;
//! - current caller: those formats and the time zone for defaults, views and
//!   program units, and `USER`;
//! - definer: privileges and the name scope of a definer-rights unit (the
//!   owner's schema);
//! - statement runtime: the clock, binds and sequence values.
//!
//! Passwords, connection resources and transaction options are never stored.
//!
//! Stored text is compiled from source in its definition context against the
//! statement's catalog cut, so a dropped, recreated or altered dependency is
//! observed by the next use. Program units also keep the names they referred
//! to, only to report their validity.

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use trixdb_core::Dialect;

/// Session binding settings captured with a stored definition (G13.A).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BindSettings {
    /// `NLS_DATE_FORMAT` captured at creation, when set.
    pub date_format: Option<String>,
    /// `NLS_TIMESTAMP_FORMAT` captured at creation, when set.
    pub timestamp_format: Option<String>,
    /// Session time zone offset in minutes east of UTC.
    pub time_zone_minutes: i16,
    /// Named session time zone region, when set.
    pub time_zone_region: Option<String>,
}

/// The session settings a MySQL definition was written under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MySqlLanguage {
    pub modes: trixdb_core::SqlModes,
    /// `collation_connection`, the collation of literals.
    pub collation: trixdb_core::CollationId,
    /// The default collation of `character_set_client`.
    pub client: trixdb_core::CollationId,
}

impl Default for MySqlLanguage {
    fn default() -> Self {
        Self {
            modes: trixdb_core::SqlModes::DEFAULT,
            collation: trixdb_core::CollationId::UTF8MB4_0900_AI_CI,
            client: trixdb_core::CollationId::UTF8MB4_0900_AI_CI,
        }
    }
}

impl BindSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The language context under which a stored object was created.
/// Persisted with tables, views, defaults, checks, and program units so stored
/// text always re-parses and re-binds under its definition language.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CreationContext {
    pub dialect: Dialect,
    pub schema: String,
    pub empty_string_as_null: bool,
    /// The text was written by a session without TrixDB's extensions, so it
    /// has none either, whoever uses the object.
    #[serde(default)]
    pub strict_vendor: bool,
    /// The release the text was written for.
    #[serde(default)]
    pub release: trixdb_core::Release,
    /// Creation-captured binding settings (G13.A). Older catalog objects
    /// without the field decode to defaults.
    #[serde(default)]
    pub settings: BindSettings,
    /// What a MySQL session reads text under besides its dialect.
    #[serde(default)]
    pub mysql: MySqlLanguage,
    /// Principal id of the user owning the object's schema when the text was
    /// stored, so a user dropped and created again under that name is not the
    /// definer. Zero when the schema had no user principal (the embedded
    /// owner) and on legacy records. Stamped when the record is persisted.
    #[serde(default)]
    pub owner_id: u64,
}

impl Default for CreationContext {
    fn default() -> Self {
        Self::new(Dialect::Oracle, "DEFAULT", true)
    }
}

impl CreationContext {
    pub fn new(dialect: Dialect, schema: impl Into<String>, empty_string_as_null: bool) -> Self {
        Self {
            dialect,
            schema: schema.into(),
            empty_string_as_null,
            strict_vendor: false,
            release: trixdb_core::Release::default(),
            settings: BindSettings::default(),
            mysql: MySqlLanguage::default(),
            owner_id: 0,
        }
    }
}

/// How stored text is read: the part of a [`CreationContext`] that replaces
/// the caller's own settings while the text runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefinitionLanguage {
    pub dialect: Dialect,
    pub empty_string_as_null: bool,
    pub strict_vendor: bool,
    pub release: trixdb_core::Release,
    pub mysql: MySqlLanguage,
}

impl CreationContext {
    /// What the stored text parses as.
    pub fn source_language(&self) -> trixdb_core::Language {
        trixdb_core::Language {
            dialect: self.dialect,
            release: self.release,
            modes: self.mysql.modes,
        }
    }

    pub fn language(&self) -> DefinitionLanguage {
        DefinitionLanguage {
            dialect: self.dialect,
            empty_string_as_null: self.empty_string_as_null,
            strict_vendor: self.strict_vendor,
            release: self.release,
            mysql: self.mysql,
        }
    }

    pub fn set_language(&mut self, language: DefinitionLanguage) {
        self.dialect = language.dialect;
        self.empty_string_as_null = language.empty_string_as_null;
        self.strict_vendor = language.strict_vendor;
        self.release = language.release;
        self.mysql = language.mysql;
    }
}

/// Execution rights policy for stored definitions (G13, Decision D7).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RightsPolicy {
    /// Execute with the owning schema/principal's privileges (Oracle default / triggers).
    #[default]
    Definer,
    /// Execute with the invoking caller's privileges (`AUTHID CURRENT_USER`).
    CurrentUser,
}

impl RightsPolicy {
    pub fn tag(self) -> u8 {
        match self {
            Self::Definer => 1,
            Self::CurrentUser => 2,
        }
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            1 => Self::Definer,
            2 => Self::CurrentUser,
            _ => return None,
        })
    }
}

/// What one entry of a [`DefinitionCache`] was compiled from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DefinitionKey {
    View {
        id: u32,
        version: u64,
    },
    Default {
        table: u32,
        version: u64,
        column: usize,
    },
    /// The bound forms of one column default, per caller setting.
    BoundDefault {
        table: u32,
        version: u64,
        column: usize,
    },
    Generated {
        table: u32,
        version: u64,
        column: usize,
    },
    /// The bound CHECK predicates of one table version.
    BoundChecks {
        table: u32,
        version: u64,
    },
    /// The bound generated columns of one table version.
    BoundGenerated {
        table: u32,
        version: u64,
    },
}

/// Compiled forms of the stored text of one set of table and view
/// definitions. The catalog replaces the whole cache when any of them changes,
/// so an entry never outlives a definition it was built from. Nothing in it is
/// persisted, and a failed build stores nothing: a view whose table was dropped
/// is compiled again once the table is back.
#[derive(Default)]
pub struct DefinitionCache(Mutex<HashMap<DefinitionKey, Arc<dyn Any + Send + Sync>>>);

impl DefinitionCache {
    /// The entry for `key`, built and stored when absent.
    pub fn get_or_try_init<T: Any + Send + Sync, E>(
        &self,
        key: DefinitionKey,
        build: impl FnOnce() -> Result<T, E>,
    ) -> Result<Arc<T>, E> {
        let stored = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned();
        if let Some(artifact) = stored.and_then(|stored| stored.downcast::<T>().ok()) {
            return Ok(artifact);
        }
        // Built outside the lock: compiling a definition may compile another.
        let artifact = Arc::new(build()?);
        let shared: Arc<dyn Any + Send + Sync> = artifact.clone();
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, shared);
        Ok(artifact)
    }
}

impl fmt::Debug for DefinitionCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DefinitionCache")
    }
}

/// The compiled form of one immutable catalog definition, built on first use.
///
/// It belongs to the definition object that holds it: replacing or dropping
/// the definition discards it, so there is no key to go stale and no
/// process-wide cache. It is never persisted, never takes part in equality,
/// and a clone (the start of a modified definition) starts empty.
#[derive(Default)]
pub struct CompiledSlot(OnceLock<Arc<dyn Any + Send + Sync>>);

impl CompiledSlot {
    /// The stored artifact, building and storing it when absent. A failed
    /// build stores nothing.
    pub fn get_or_try_init<T: Any + Send + Sync, E>(
        &self,
        build: impl FnOnce() -> Result<T, E>,
    ) -> Result<Arc<T>, E> {
        if let Some(stored) = self.0.get()
            && let Ok(artifact) = Arc::clone(stored).downcast::<T>()
        {
            return Ok(artifact);
        }
        let artifact = Arc::new(build()?);
        let shared: Arc<dyn Any + Send + Sync> = artifact.clone();
        // A concurrent first use may have won; both built from the same source.
        let _ = self.0.set(shared);
        Ok(artifact)
    }
}

impl Clone for CompiledSlot {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for CompiledSlot {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for CompiledSlot {}

impl fmt::Debug for CompiledSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CompiledSlot")
    }
}

/// What a bound form of a table's stored expressions was built from. A
/// definition being altered keeps its version until it is persisted, so a
/// cached form is reused only when this still matches.
#[derive(PartialEq)]
struct BoundSource {
    columns: Vec<(String, trixdb_core::DataType)>,
    text: Vec<(String, String, CreationContext)>,
}

impl BoundSource {
    fn clone_source(&self) -> Self {
        Self {
            columns: self.columns.clone(),
            text: self.text.clone(),
        }
    }
}

/// The bound form of `text` (name, source, context) over `table`, cached in
/// the catalog under the table's version. Only for expressions that bind from
/// their creation context alone: checks and generated columns.
pub fn bound_table_expressions<T: Send + Sync + 'static>(
    catalog: &crate::catalog::CatalogState,
    key: DefinitionKey,
    table: &crate::catalog::TableDef,
    text: Vec<(String, String, CreationContext)>,
    build: impl Fn() -> Result<T, trixdb_core::DbError>,
) -> Result<Arc<T>, trixdb_core::DbError> {
    let source = BoundSource {
        columns: table
            .columns
            .iter()
            .map(|column| (column.name.clone(), column.data_type.clone()))
            .collect(),
        text,
    };
    let cached = catalog.definitions().get_or_try_init(key, || {
        let bound = Arc::new(build()?);
        Ok::<_, trixdb_core::DbError>((source.clone_source(), bound))
    })?;
    if cached.0 == source {
        return Ok(Arc::clone(&cached.1));
    }
    Ok(Arc::new(build()?))
}

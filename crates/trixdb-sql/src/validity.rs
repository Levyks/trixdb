//! Unified plan validity, dependency keys, and execution-time session value slots (G05).
//!
//! Replaces split `ContextFingerprint` / `DialectFingerprint` checks with one
//! immutable dependency model (`BindKey` + `Validity`) and explicit per-execution
//! `RuntimeSlotFrame` so prepared handles never inherit creator session state.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

use trixdb_core::{DataType, Value};

use crate::config::SessionConfig;
use crate::dialect::Dialect;

/// Dialect / version profile identifier for binding.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProfileId {
    pub dialect: Dialect,
    pub version_epoch: u32,
}

/// Literal conversion settings that affect compile-time typing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LiteralSettings {
    pub date_format: String,
    pub timestamp_format: String,
    pub empty_string_is_null: bool,
}

/// Complete immutable binding environment key.
///
/// Any change to schema, search path, SQL modes, collation, date/literal
/// settings, or bind types produces a distinct `BindKey`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BindKey {
    pub profile: ProfileId,
    pub schema: String,
    pub search_path: Arc<[String]>,
    pub language_epoch: u32,
    pub modes: u64,
    pub collation: String,
    pub literal_settings: LiteralSettings,
    pub bind_types: Arc<[Option<DataType>]>,
}

impl BindKey {
    /// Capture the current binding key from a session configuration and bind types.
    pub fn from_session(config: &SessionConfig, bind_types: &[Option<DataType>]) -> Self {
        Self {
            profile: ProfileId {
                dialect: config.dialect,
                version_epoch: 1,
            },
            schema: config.schema.clone(),
            search_path: Arc::from([config.schema.clone()]),
            language_epoch: 1,
            modes: 0,
            collation: "BINARY".to_string(),
            literal_settings: LiteralSettings {
                date_format: config.nls_date_format.clone(),
                timestamp_format: config.nls_timestamp_format.clone(),
                empty_string_is_null: config.dialect == Dialect::Oracle,
            },
            bind_types: Arc::from(bind_types.to_vec()),
        }
    }
}

/// Resolved object or negative-resolution dependency recorded during binding.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ObjectVersion {
    pub schema: String,
    pub name: String,
    /// `None` represents a negative resolution (name did not exist in this
    /// schema during binding, guarding against shadowing by a later CREATE).
    pub object_id: Option<u64>,
    pub generation: u64,
}

/// Full validity proof for a compiled plan or prepared handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validity {
    pub engine_id: u64,
    pub bind: BindKey,
    /// Conservative catalog generation guard until per-object dependency
    /// completeness is proven across all DDL forms.
    pub catalog_generation: u64,
    pub objects: Arc<[ObjectVersion]>,
}

impl Validity {
    /// Check whether this compiled artifact is still valid for the given
    /// engine instance, binding key, and pinned catalog generation.
    pub fn is_valid(&self, engine_id: u64, bind: &BindKey, pinned_generation: u64) -> bool {
        self.engine_id == engine_id
            && self.catalog_generation == pinned_generation
            && self.bind == *bind
    }
}

/// When an expression or slot may be evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EvalTime {
    /// Pure constant foldable at compile time.
    Compile,
    /// Captured once at statement execution boundary.
    Execution,
    /// Evaluated per row.
    PerRow,
    /// Non-deterministic / side-effecting (e.g. sequences, random).
    Volatile,
}

/// Dynamic session values that must never be folded into compiled literals.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RuntimeSlot {
    User,
    UserId,
    Clock,
    Zone,
    LastId,
    PreviousCount,
    Variable(String),
}

/// Per-execution frame of dynamic session values, populated once at the
/// statement boundary (and freshly for nested calls).
#[derive(Debug, Clone, Default)]
pub struct RuntimeSlotFrame {
    pub user: String,
    pub user_id: u64,
    pub clock_micros: i64,
    pub timezone_offset_secs: i32,
    pub last_insert_id: i64,
    pub previous_row_count: i64,
    pub variables: HashMap<String, Value>,
}

impl RuntimeSlotFrame {
    pub fn resolve(&self, slot: &RuntimeSlot) -> Value {
        match slot {
            RuntimeSlot::User => Value::String(self.user.clone()),
            RuntimeSlot::UserId => Value::Int(self.user_id as i64),
            RuntimeSlot::Clock => Value::Timestamp(self.clock_micros),
            RuntimeSlot::Zone => Value::Int(self.timezone_offset_secs as i64),
            RuntimeSlot::LastId => Value::Int(self.last_insert_id),
            RuntimeSlot::PreviousCount => Value::Int(self.previous_row_count),
            RuntimeSlot::Variable(name) => self
                .variables
                .get(name)
                .cloned()
                .unwrap_or(Value::Null),
        }
    }
}

/// Cache bounded by both entry count and approximate byte footprint.
#[derive(Debug, Clone)]
pub struct BoundedCache<K, V> {
    entries: HashMap<K, (V, usize)>,
    max_entries: usize,
    max_bytes: usize,
    used_bytes: usize,
}

impl<K: Eq + Hash, V> BoundedCache<K, V> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1024),
            used_bytes: 0,
        }
    }

    pub fn get(&self, key: &K) -> Option<&V> {
        self.entries.get(key).map(|(v, _)| v)
    }

    pub fn insert(&mut self, key: K, value: V, approx_bytes: usize) {
        if approx_bytes > self.max_bytes {
            return;
        }
        if let Some((_, old_bytes)) = self.entries.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(old_bytes);
        }
        if self.entries.len() >= self.max_entries
            || self.used_bytes.saturating_add(approx_bytes) > self.max_bytes
        {
            self.clear();
        }
        self.used_bytes = self.used_bytes.saturating_add(approx_bytes);
        self.entries.insert(key, (value, approx_bytes));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.used_bytes = 0;
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }
}

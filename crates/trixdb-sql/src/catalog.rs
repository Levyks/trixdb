//! Persistent catalog metadata and its committed in-memory cache.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use trixdb_core::{DataType, DbError, PartitionMeta, PartitionSpec};
use trixdb_storage::key_codec;
use trixdb_storage::{Storage, Transaction};

use crate::expr::{Scope, ScopeColumn};

/// Catalog key namespace extensions used for internal counters and namespace
/// guards. The storage codec reserves `0x10..=0x14`; `0x15`, `0x16`, `0x18`,
/// and `0x19` are SQL-engine metadata extensions and never overlap user row keys because
/// those live behind `[table_id][0x01|0x02]` prefixes.
const META_COUNTER: u8 = 0x15;
const META_SEQUENCE_CATALOG: u8 = 0x16;
const META_PARTITION_BUCKET: u8 = 0x18;
const META_VIEW_CATALOG: u8 = 0x19;
/// Namespace (user/schema) registry entries: stable user identities.
/// Key layout: tag, schema bytes. Value: 8-byte big-endian user id.
/// 0x1B — 0x1A is the storage format marker (kv.rs), not catalog keyspace.
const META_NAMESPACE_CATALOG: u8 = 0x1B;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnDef {
    pub name: String,
    pub data_type: DataType,
    pub nullable: bool,
    pub hidden: bool,
    /// SQL expression text captured from DDL. It is parsed and bound at insert
    /// time so deterministic literals and SYSDATE-style defaults both work.
    pub default_sql: Option<String>,
    /// Declared spelling exactly as written in the creating DDL (quotes
    /// stripped), captured per architecture invariant 2 — the canonical
    /// `name` is the case-insensitive resolution key, never the identity.
    /// Empty means the spelling is the canonical key itself (older catalog
    /// objects predating capture, internal synthetic columns).
    pub spelling: String,
}

impl ColumnDef {
    pub fn visible(name: impl Into<String>, data_type: DataType, nullable: bool) -> Self {
        Self {
            name: name.into(),
            data_type,
            nullable,
            hidden: false,
            default_sql: None,
            spelling: String::new(),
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
            hidden: true,
            default_sql: None,
            spelling: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexColumnDef {
    pub column_idx: usize,
    pub desc: bool,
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

/// Unique-constraint NULL policy, persisted per constraint at creation time
/// (K3.2). Writers always follow the definition's policy, never the current
/// session dialect.
///
/// Oracle: multiple all-NULL keys are allowed, but a repeated partially NULL
/// composite whose remaining values are equal is rejected — uniqueness is
/// exempt only when every component is NULL.
/// MySQL: any key containing a NULL is exempt from uniqueness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UniqueNulls {
    ExemptAllNull,
    ExemptAnyNull,
}

impl UniqueNulls {
    /// Oracle semantics: uniqueness applies unless every component is NULL.
    pub fn oracle() -> Self {
        Self::ExemptAllNull
    }

    /// Whether a unique guard/validation is required for this key.
    pub fn guard_required(&self, key: &[trixdb_core::Value]) -> bool {
        match self {
            UniqueNulls::ExemptAllNull => !key.iter().all(trixdb_core::Value::is_null),
            UniqueNulls::ExemptAnyNull => !key.iter().any(trixdb_core::Value::is_null),
        }
    }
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
}

impl IndexDef {
    pub fn is_primary_alias(&self) -> bool {
        self.kind == IndexKind::PrimaryAlias
    }

    /// Whether this index produces physical secondary entries. Only
    /// secondaries write `t|02|i` keys, participate in unique-index guards
    /// and are eligible for secondary scan paths.
    pub fn is_physical_secondary(&self) -> bool {
        self.kind == IndexKind::Secondary
    }
}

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
    pub creation: crate::config::CreationContext,
    pub checks: Vec<CheckDef>,
    pub foreign_keys: Vec<ForeignKeyDef>,
}

/// Declared CHECK constraint. The predicate is stored as SQL text and bound
/// under the table's creation context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckDef {
    pub name: String,
    pub expr_sql: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeleteRule {
    NoAction,
    Cascade,
    SetNull,
}

/// Declared foreign key. `columns` and `parent_columns` are column slots held
/// in the key order of the referenced primary key or unique index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForeignKeyDef {
    pub name: String,
    pub columns: Vec<usize>,
    pub parent_schema: String,
    pub parent_table: String,
    pub parent_columns: Vec<usize>,
    pub on_delete: DeleteRule,
}

impl TableDef {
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

    /// Declared types of the primary-key columns in key order, for
    /// schema-directed canonical key encoding.
    pub fn pk_types(&self) -> Vec<DataType> {
        self.primary_key
            .iter()
            .map(|index| self.columns[*index].data_type.clone())
            .collect()
    }

    /// Declared types of one index's columns in key order.
    pub fn index_types(&self, index: &IndexDef) -> Vec<DataType> {
        index
            .columns
            .iter()
            .map(|column| self.columns[column.column_idx].data_type.clone())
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

    pub fn scope(&self, qualifier: Option<String>) -> Scope {
        Scope {
            columns: self
                .columns
                .iter()
                .map(|column| {
                    ScopeColumn::new(
                        column.name.clone(),
                        qualifier.clone().or_else(|| Some(self.name.clone())),
                        column.data_type.clone(),
                        column.hidden,
                    )
                })
                .collect(),
        }
    }

    pub fn partition_column_name(&self) -> Option<&str> {
        self.partition
            .as_ref()
            .and_then(|spec| self.columns.get(spec.column_idx))
            .map(|column| column.name.as_str())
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
    pub creation: crate::config::CreationContext,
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

    pub fn scope(&self, qualifier: Option<String>) -> Scope {
        Scope {
            columns: self
                .columns
                .iter()
                .map(|column| {
                    ScopeColumn::new(
                        column.name.clone(),
                        qualifier.clone().or_else(|| Some(self.name.clone())),
                        column.data_type.clone(),
                        false,
                    )
                })
                .collect(),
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
}

/// One immutable committed catalog state (C3). Every reader that pins this
/// Arc observes a single consistent cut — tables, views, sequences, partition
/// membership and the destructive schema generation never skew against each
/// other, because the state itself is immutable and publication is one
/// atomic pointer swap.
#[derive(Debug, Default)]
pub struct CatalogState {
    tables: BTreeMap<(String, String), Arc<TableDef>>,
    views: BTreeMap<(String, String), Arc<ViewDef>>,
    sequences: BTreeMap<(String, String), Arc<SequenceDef>>,
    /// Latest committed partition metadata by table. Partition DDL and
    /// interval-partition creation are catalog operations; Oracle exposes
    /// their committed effects globally rather than making namespace membership
    /// part of a reader's row snapshot.
    partitions: BTreeMap<u32, Vec<PartitionMeta>>,
    /// Stable namespace identities: schema name → user id assigned once at
    /// first registration and never renumbered, persisted in the catalog
    /// keyspace. Oracle user ids are arbitrary unique integers; allocation
    /// order, not name order, decides them.
    namespaces: BTreeMap<String, u64>,
    principals: BTreeMap<String, crate::security::Principal>,
    /// Grant records and whether each carries its grant or admin option.
    grants: BTreeMap<crate::security::GrantKey, bool>,
    /// Monotonic committed-catalog version. SQL plan caches key on this
    /// generation so DDL and interval-partition publication invalidate cached
    /// object shapes without every read paying a catalog reload. Never
    /// decrements and is never reused across drop/recreate.
    generation: u64,
    /// Advisory optimizer statistics, shared by every later cut.
    statistics: Arc<crate::statistics::StatisticsStore>,
}

impl CatalogState {
    pub(crate) fn statistics(&self) -> &crate::statistics::StatisticsStore {
        &self.statistics
    }

    pub(crate) fn with_forked_statistics(&self) -> Self {
        Self {
            tables: self.tables.clone(),
            views: self.views.clone(),
            sequences: self.sequences.clone(),
            partitions: self.partitions.clone(),
            namespaces: self.namespaces.clone(),
            principals: self.principals.clone(),
            grants: self.grants.clone(),
            generation: self.generation,
            statistics: Arc::new(self.statistics.fork_snapshot()),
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
        // Cheap negative proof first (E9): this runs after EVERY successful
        // statement, and the overwhelming common case is that nothing was
        // added — cloning the whole partition map before discovering that
        // was measurable per-statement overhead. The scan compares ids only;
        // the clone happens only when a merge is actually needed.
        let anything_new = live.partitions.iter().any(|(table_id, parts)| {
            let entry = self.partitions.get(table_id);
            parts
                .iter()
                .any(|part| entry.is_none_or(|e| !e.iter().any(|p| p.id == part.id)))
        });
        if !anything_new {
            return None;
        }
        let mut merged = self.partitions.clone();
        let mut changed = false;
        for (table_id, parts) in &live.partitions {
            let entry = merged.entry(*table_id).or_default();
            for part in parts {
                if !entry.iter().any(|p| p.id == part.id) {
                    entry.push(part.clone());
                    changed = true;
                }
            }
        }
        if !changed {
            return None;
        }
        for parts in merged.values_mut() {
            parts.sort_by_key(|part| part.low_bound);
        }
        Some(CatalogState {
            tables: self.tables.clone(),
            views: self.views.clone(),
            sequences: self.sequences.clone(),
            partitions: merged,
            namespaces: self.namespaces.clone(),
            principals: self.principals.clone(),
            grants: self.grants.clone(),
            generation: self.generation,
            statistics: Arc::clone(&self.statistics),
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn table(&self, schema: &str, name: &str) -> Option<Arc<TableDef>> {
        self.tables
            .get(&(schema.to_string(), name.to_string()))
            .cloned()
    }

    /// Stable user id for a registered namespace, if present.
    pub fn namespace_user_id(&self, schema: &str) -> Option<u64> {
        self.namespaces.get(schema).copied()
    }

    /// This state's objects with `live`'s users, roles and grants.
    pub(crate) fn with_security_of(&self, live: &CatalogState) -> CatalogState {
        CatalogState {
            tables: self.tables.clone(),
            views: self.views.clone(),
            sequences: self.sequences.clone(),
            partitions: self.partitions.clone(),
            namespaces: live.namespaces.clone(),
            principals: live.principals.clone(),
            grants: live.grants.clone(),
            generation: self.generation,
            statistics: Arc::clone(&self.statistics),
        }
    }

    /// The user or role record called `name`.
    pub fn principal(&self, name: &str) -> Option<crate::security::Principal> {
        self.principals.get(name).copied()
    }

    /// Every user and role.
    pub fn principals(&self) -> impl Iterator<Item = (&str, crate::security::Principal)> + '_ {
        self.principals.iter().map(|(name, p)| (name.as_str(), *p))
    }

    /// Every grant with whether it carries its grant or admin option.
    pub fn grants(&self) -> impl Iterator<Item = (&crate::security::GrantKey, bool)> + '_ {
        self.grants.iter().map(|(grant, option)| (grant, *option))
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
        self.views
            .get(&(schema.to_string(), name.to_string()))
            .cloned()
    }

    pub fn sequence(&self, schema: &str, name: &str) -> Option<Arc<SequenceDef>> {
        self.sequences
            .get(&(schema.to_string(), name.to_string()))
            .cloned()
    }

    pub fn tables(&self) -> impl Iterator<Item = &Arc<TableDef>> + '_ {
        self.tables.values()
    }

    pub fn table_count(&self) -> usize {
        self.tables.len()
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
        self.tables
            .values()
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
        let state = Self::load_state(&txn)?;
        txn.rollback();
        let generation = state.generation;
        Ok(Self {
            state: Arc::new(RwLock::new(Arc::new(state))),
            next_generation: Arc::new(AtomicU64::new(generation + 1)),
        })
    }

    /// Read the committed catalog contents from an open partition-zero
    /// snapshot into one immutable state.
    fn load_state(txn: &Transaction) -> Result<CatalogState, DbError> {
        let mut tables = BTreeMap::new();
        let mut views = BTreeMap::new();
        let mut sequences = BTreeMap::new();
        let mut partitions = BTreeMap::new();
        for (_, value) in scan_prefix(txn, 0, &key_codec::meta_table_catalog_prefix())? {
            let table: TableDef = crate::catalog_codec::decode_table(&value)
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
        for (key, value) in scan_prefix(txn, 0, &[crate::security::META_PRINCIPAL])? {
            let name = String::from_utf8_lossy(&key[1..]).into_owned();
            principals.insert(name, crate::security::decode_principal(&value)?);
        }
        let mut grants = BTreeMap::new();
        for (key, value) in scan_prefix(txn, 0, &[crate::security::META_GRANT])? {
            grants.insert(
                crate::security::decode_grant_key(&key)?,
                value.first() == Some(&1),
            );
        }
        Ok(CatalogState {
            tables,
            views,
            sequences,
            partitions,
            namespaces,
            principals,
            grants,
            generation: 0,
            statistics: Arc::default(),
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
            state: Arc::new(RwLock::new(Arc::new(state.with_forked_statistics()))),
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

    /// Test-fixture injection: publish a new immutable state with this table
    /// added. Production publication goes through the commit-completion diff
    /// path; this exists so planner unit fixtures can build catalogs without
    /// a storage engine.
    #[doc(hidden)]
    pub fn insert_table_cache(&self, table: TableDef) {
        let current = self.pin();
        let mut tables = current.tables.clone();
        tables.insert((table.schema.clone(), table.name.clone()), Arc::new(table));
        let generation = self.next_generation.fetch_add(1, Ordering::AcqRel);
        *self.state.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(CatalogState {
            tables,
            views: current.views.clone(),
            sequences: current.sequences.clone(),
            partitions: current.partitions.clone(),
            namespaces: current.namespaces.clone(),
            principals: current.principals.clone(),
            grants: current.grants.clone(),
            generation,
            statistics: Arc::clone(&current.statistics),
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
}

pub fn persist_table(txn: &mut Transaction, table: &TableDef) -> Result<(), DbError> {
    let payload = crate::catalog_codec::encode_table(table);
    txn.put(0, key_codec::meta_table_catalog_key(table.id), payload);
    txn.put(
        0,
        key_codec::meta_name_index_key(&table.schema, &table.name),
        table.id.to_be_bytes().to_vec(),
    );
    Ok(())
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
    let payload = crate::catalog_codec::encode_view(view);
    txn.put(0, view_catalog_key(view.id), payload);
    // Tables and views share Oracle's schema-object namespace. Writing the same
    // deterministic name key from either object type makes concurrent creation
    // of conflicting names collide at the commit coordinator.
    txn.put(
        0,
        key_codec::meta_name_index_key(&view.schema, &view.name),
        view.id.to_be_bytes().to_vec(),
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
    let payload = crate::catalog_codec::encode_sequence(sequence);
    txn.put(
        0,
        sequence_catalog_key(&sequence.schema, &sequence.name),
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
pub(crate) fn namespace_id_in_txn(txn: &Transaction, schema: &str) -> Result<u64, DbError> {
    txn.get(0, &namespace_catalog_key(schema))?
        .and_then(|bytes| bytes.try_into().ok())
        .map(u64::from_be_bytes)
        .ok_or_else(|| DbError::Storage("missing namespace catalog entry".into()))
}

pub(crate) fn delete_namespace_in_txn(txn: &mut Transaction, schema: &str) {
    txn.delete(0, namespace_catalog_key(schema));
}

/// An id for a role, from the counter user ids come from.
pub(crate) fn allocate_principal_id(txn: &mut Transaction) -> Result<u64, DbError> {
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
pub(crate) fn commit_metadata_mutation<T>(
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
pub fn allocate_table_rowids(
    storage: &Storage,
    table_id: u32,
    count: u64,
) -> Result<i64, DbError> {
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
            .ok_or_else(|| DbError::Constraint(format!("sequence {} overflow", sequence.name)))?,
    };
    if sequence.increment > 0 {
        if let Some(max) = sequence.max_value
            && next > max
        {
            if !sequence.cycle {
                return Err(DbError::Constraint(format!(
                    "sequence {} exceeds MAXVALUE",
                    sequence.name
                )));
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
            return Err(DbError::Constraint(format!(
                "sequence {} exceeds MINVALUE",
                sequence.name
            )));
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
        txn.context_mut().conflict_keys.push((0, catalog_key));
        let next = advance_sequence_value(read_sequence_state(txn, sequence.id)?, sequence)?;
        write_sequence_state(txn, sequence.id, next);
        Ok(next)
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
    txn.put(
        0,
        partition_bucket_key(table_id, partition.low_bound, partition.high_bound),
        partition.id.to_be_bytes().to_vec(),
    );
}

pub fn delete_partition_bucket_guard(
    txn: &mut Transaction,
    table_id: u32,
    partition: &PartitionMeta,
) {
    txn.delete(
        0,
        partition_bucket_key(table_id, partition.low_bound, partition.high_bound),
    );
}

/// One staged catalog mutation decoded from a transaction's write buffer
/// (C3). Diff construction is fallible and happens before commit; applying
/// the diff inside the publication completion is infallible.
#[derive(Debug)]
pub(crate) enum CatalogDiffOp {
    PutNamespace(String, u64),
    DropNamespace(String),
    PutPrincipal(String, crate::security::Principal),
    DropPrincipal(String),
    PutGrant(crate::security::GrantKey, bool),
    DropGrant(crate::security::GrantKey),
    PutTable(Arc<TableDef>),
    DropTable(u32),
    PutView(Arc<ViewDef>),
    DropView(u32),
    PutSequence(Arc<SequenceDef>),
    DropSequence(String, String),
    PutPartition(u32, PartitionMeta),
    DropPartition(u32, u64),
}

/// Decoded catalog diff of one transaction. Empty diffs carry no publication
/// work — pure DML commits never build one.
#[derive(Debug, Default)]
pub(crate) struct CatalogDiff {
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
    /// Decode the catalog-definition writes out of a transaction write
    /// buffer. Keys outside the definition keyspaces — the redundant name
    /// index, sequence runtime values, two-phase WAL, uniqueness guards,
    /// counters — are not catalog state and are ignored here; their presence
    /// never makes a commit catalog-bearing.
    pub(crate) fn from_write_buf(
        write_buf: &std::collections::BTreeMap<(u64, Vec<u8>), trixdb_storage::WriteOp>,
    ) -> Result<Option<CatalogDiff>, DbError> {
        let mut diff = CatalogDiff::default();
        for ((partition, key), op) in write_buf {
            if *partition != 0 {
                continue;
            }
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
                        diff.ops.push(CatalogDiffOp::PutNamespace(
                            schema,
                            u64::from_be_bytes(raw),
                        ));
                    }
                    trixdb_storage::WriteOp::Delete => {
                        diff.ops.push(CatalogDiffOp::DropNamespace(schema));
                    }
                }
            } else if tag == crate::security::META_PRINCIPAL {
                let name = String::from_utf8_lossy(&key[1..]).into_owned();
                diff.ops.push(match op {
                    trixdb_storage::WriteOp::Put(payload) => CatalogDiffOp::PutPrincipal(
                        name,
                        crate::security::decode_principal(payload)?,
                    ),
                    trixdb_storage::WriteOp::Delete => CatalogDiffOp::DropPrincipal(name),
                });
            } else if tag == crate::security::META_GRANT {
                let grant = crate::security::decode_grant_key(key)?;
                diff.ops.push(match op {
                    trixdb_storage::WriteOp::Put(payload) => {
                        CatalogDiffOp::PutGrant(grant, payload.first() == Some(&1))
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
        for op in &self.ops {
            match op {
                CatalogDiffOp::PutTable(table) => {
                    tables.insert((table.schema.clone(), table.name.clone()), table.clone());
                }
                CatalogDiffOp::DropTable(id) => {
                    let key = tables
                        .iter()
                        .find(|(_, t)| t.id == *id)
                        .map(|(k, _)| k.clone());
                    if let Some(key) = key {
                        tables.remove(&key);
                    }
                    partitions.remove(id);
                }
                CatalogDiffOp::PutView(view) => {
                    views.insert((view.schema.clone(), view.name.clone()), view.clone());
                }
                CatalogDiffOp::DropView(id) => {
                    let key = views
                        .iter()
                        .find(|(_, v)| v.id == *id)
                        .map(|(k, _)| k.clone());
                    if let Some(key) = key {
                        views.remove(&key);
                    }
                }
                CatalogDiffOp::PutSequence(sequence) => {
                    sequences.insert(
                        (sequence.schema.clone(), sequence.name.clone()),
                        sequence.clone(),
                    );
                }
                CatalogDiffOp::DropSequence(schema, name) => {
                    sequences.remove(&(schema.clone(), name.clone()));
                }
                CatalogDiffOp::PutPartition(table_id, meta) => {
                    let entry = partitions.entry(*table_id).or_default();
                    match entry.iter_mut().find(|p| p.id == meta.id) {
                        Some(existing) => *existing = meta.clone(),
                        None => entry.push(meta.clone()),
                    }
                    entry.sort_by_key(|part| part.low_bound);
                }
                CatalogDiffOp::DropPartition(table_id, partition_id) => {
                    if let Some(entry) = partitions.get_mut(table_id) {
                        entry.retain(|p| p.id != *partition_id);
                        if entry.is_empty() {
                            partitions.remove(table_id);
                        }
                    }
                }
                CatalogDiffOp::PutNamespace(schema, user_id) => {
                    namespaces.insert(schema.clone(), *user_id);
                }
                CatalogDiffOp::DropNamespace(schema) => {
                    namespaces.remove(schema);
                }
                CatalogDiffOp::PutPrincipal(name, principal) => {
                    principals.insert(name.clone(), *principal);
                }
                CatalogDiffOp::DropPrincipal(name) => {
                    principals.remove(name);
                }
                CatalogDiffOp::PutGrant(grant, option) => {
                    grants.insert(grant.clone(), *option);
                }
                CatalogDiffOp::DropGrant(grant) => {
                    grants.remove(grant);
                }
            }
        }
        CatalogState {
            tables,
            views,
            sequences,
            partitions,
            namespaces,
            principals,
            grants,
            generation,
            statistics: Arc::clone(&base.statistics),
        }
    }
}

impl Catalog {
    /// Publish a prebuilt diff atomically with its commit (C3). Runs inside
    /// the coordinator's publication critical section: applies the diff onto
    /// whatever state is current — never a stale prebuild — assigns the next
    /// generation and swaps the cell in one infallible step.
    pub(crate) fn publish_diff(&self, diff: CatalogDiff) {
        let generation = self.next_generation.fetch_add(1, Ordering::AcqRel);
        let mut cell = self.state.write().unwrap_or_else(|e| e.into_inner());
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
    out.sort_by_key(|part| part.low_bound);
    Ok(out)
}

/// Read partition metadata using the catalog cache as the committed-current
/// base and overlay entries visible only in the current transaction. This
/// preserves read-your-own-writes for lazily created interval partitions while
/// ensuring partition drops performed by retention/DDL are namespace changes
/// visible to subsequent statements even in an older row snapshot.
pub fn scan_partitions_visible(
    txn: &Transaction,
    catalog: &CatalogState,
    table_id: u32,
) -> Result<Vec<PartitionMeta>, DbError> {
    let mut by_id: BTreeMap<u64, PartitionMeta> = catalog
        .partitions(table_id)
        .iter()
        .cloned()
        .map(|part| (part.id, part))
        .collect();
    for part in scan_partitions(txn, table_id)? {
        // Entries already present in the committed catalog cache win over the
        // transaction snapshot. Entries absent from the cache are included
        // only when this transaction itself wrote them; otherwise they are
        // stale metadata for a partition dropped after the snapshot opened.
        let key = key_codec::meta_partition_key(table_id, part.id);
        let written_here = matches!(
            txn.context().write_buf.get(&(0, key.clone())),
            Some(trixdb_storage::WriteOp::Put(_))
        );
        if written_here {
            by_id.entry(part.id).or_insert(part);
        }
    }
    let mut out: Vec<_> = by_id.into_values().collect();
    out.sort_by_key(|part| part.low_bound);
    Ok(out)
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

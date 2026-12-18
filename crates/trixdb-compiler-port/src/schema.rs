//! Typed schema commands. The frontend resolves names, types, stored text and
//! vendor options; the engine validates them against the statement's catalog
//! cut, writes the catalog and maintains the data they describe.
//!
//! Stored expressions travel as text because text is what the catalog keeps.
//! The engine binds them through [`crate::Compiler::bind_definition`] once the
//! table they belong to is known.

use std::collections::{BTreeMap, BTreeSet};

use trixdb_catalog::{
    ColumnDef, DeleteRule, IdentityGeneration, IndexAttributes, IndexKind, Label, ProgramUnitKind,
    RightsPolicy, TempTableScope,
};
use trixdb_core::{
    ConstraintState, DataType, IntervalUnit, PartitionKeyFunction, PartitionMethod, Value,
};

use crate::dml::SourceQuery;
use crate::profile::{CreateSequence, RenameTable, TruncateTable};

/// A resolved object name with the spelling it was declared with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewObject {
    pub schema: String,
    pub name: String,
    pub spelling: String,
}

/// A resolved reference to an object.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ObjectTarget {
    pub schema: String,
    pub name: String,
}

/// What a column declares beside its type, default and constraints.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColumnOptions {
    pub comment: Option<String>,
    /// A generated column declared `STORED`.
    pub stored: bool,
    pub invisible: bool,
    /// `ON UPDATE CURRENT_TIMESTAMP`.
    pub on_update_now: bool,
}

#[derive(Debug, Clone)]
pub struct TableColumn {
    pub name: String,
    pub spelling: String,
    /// `None` when the definition names no type (`CREATE TABLE ... AS`).
    pub data_type: Option<DataType>,
    pub declared_type: Option<String>,
    pub nullable: bool,
    /// Stored text of the default.
    pub default: Option<String>,
    pub default_on_null: bool,
    /// Stored text of a virtual column's expression.
    pub generated: Option<String>,
    pub identity: Option<IdentityColumn>,
    pub options: ColumnOptions,
}

#[derive(Debug, Clone)]
pub struct IdentityColumn {
    pub generation: IdentityGeneration,
    /// Options of the backing sequence. Its name is decided by the engine.
    pub sequence: CreateSequence,
}

#[derive(Debug, Clone)]
pub enum TableConstraint {
    PrimaryKey {
        name: Option<Label>,
        columns: Vec<String>,
        state: ConstraintState,
    },
    Unique {
        name: Option<Label>,
        columns: Vec<String>,
        state: ConstraintState,
    },
    /// An index declared inside the table.
    Index(Box<NewIndex>),
    Check {
        name: Option<Label>,
        /// Set for a column-level constraint, which may only read its column.
        column: Option<String>,
        sql: String,
        state: ConstraintState,
    },
    ForeignKey {
        name: Option<Label>,
        /// The name of the index the key needs, where it makes one.
        index: Option<Label>,
        columns: Vec<String>,
        parent: ObjectTarget,
        /// Empty references the parent's primary key.
        parent_columns: Vec<String>,
        on_delete: DeleteRule,
        on_update: DeleteRule,
        state: ConstraintState,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialPartition {
    pub name: String,
    pub high_bound: i64,
}

/// One unresolved partitioning-key component. The column name is resolved to
/// a slot by the engine; `function` is the temporal extraction applied before
/// partitioning (`YEAR`, `MONTH`, `DAY` or `TO_DAYS`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionKeyInput {
    pub column: String,
    pub function: Option<PartitionKeyFunction>,
}

/// One unresolved RANGE bound item: a typed literal or `MAXVALUE`.
#[derive(Debug, Clone, PartialEq)]
pub enum PartitionRangeBound {
    Value(Value),
    MaxValue,
}

/// One explicit RANGE or RANGE COLUMNS partition. `upper` is the exclusive
/// upper tuple in key-component order.
#[derive(Debug, Clone, PartialEq)]
pub struct RangePartition {
    pub name: String,
    pub upper: Vec<PartitionRangeBound>,
}

/// One explicit LIST or LIST COLUMNS partition. Every tuple in `values` is in
/// key-component order; `default` is the catch-all partition and carries no
/// tuples.
#[derive(Debug, Clone, PartialEq)]
pub struct ListPartition {
    pub name: String,
    pub values: Vec<Vec<Value>>,
    pub default: bool,
}

/// HASH-like physical partitioning. Names may come from explicit partition
/// definitions, a count may come from `PARTITIONS n`, or both may be present
/// and must agree. With only a count the engine generates dialect-appropriate
/// names while allocating the physical partitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashPartitioning {
    pub partition_names: Option<Vec<String>>,
    pub partition_count: Option<u32>,
}

/// Physical definitions of a fixed partitioning scheme. The engine checks
/// that the family matches the declared [`PartitionMethod`].
#[derive(Debug, Clone, PartialEq)]
pub enum FixedPartitionDefinitions {
    Range(Vec<RangePartition>),
    List(Vec<ListPartition>),
    Hash(HashPartitioning),
}

/// The partitioning request of `CREATE TABLE`, before name resolution and
/// literal coercion. Interval input keeps UTC-microsecond timestamp upper
/// bounds because the Oracle frontend extracts date literals in that form;
/// fixed input stays typed but unresolved so the engine can apply the target
/// column coercion of the creating dialect.
#[derive(Debug, Clone, PartialEq)]
pub enum Partitioning {
    Interval {
        column: String,
        interval_unit: IntervalUnit,
        interval_count: u32,
        retention: Option<(IntervalUnit, u32)>,
        initial: Vec<InitialPartition>,
    },
    Fixed {
        method: PartitionMethod,
        key: Vec<PartitionKeyInput>,
        partitions: FixedPartitionDefinitions,
    },
}

/// What a new table takes its definition and first rows from.
#[derive(Debug, Clone)]
pub enum TableSource {
    Columns,
    Like(ObjectTarget),
    Query {
        query: SourceQuery,
        /// Fold the headings the query inferred.
        fold_names: bool,
        /// A declared column is the one of the query's columns that has its
        /// name; the others stand before them. Otherwise the declared list
        /// names the query's columns one by one.
        merge_by_name: bool,
        /// Stored query text of a materialized view.
        materialized: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct CreateTable {
    pub name: NewObject,
    pub if_not_exists: bool,
    pub temporary: Option<TempTableScope>,
    /// The table is a session-local temporary table, not a definition in the
    /// shared catalog.
    pub session_temporary: bool,
    pub columns: Vec<TableColumn>,
    pub constraints: Vec<TableConstraint>,
    pub partitioning: Option<Partitioning>,
    pub source: TableSource,
    pub options: TableOptions,
}

/// The options of `CREATE TABLE` and `ALTER TABLE`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableOptions {
    pub comment: Option<String>,
    /// The first generated key.
    pub next_key: Option<i64>,
    /// Options that change no result and are shown as declared. An empty value
    /// takes the option back.
    pub recorded: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct CreateView {
    pub name: NewObject,
    pub or_replace: bool,
    pub if_not_exists: bool,
    pub columns: Vec<ColumnDef>,
    pub query_sql: String,
    pub algorithm: trixdb_catalog::ViewAlgorithm,
    pub rights: RightsPolicy,
    pub check_option: trixdb_catalog::ViewCheckOption,
    /// MySQL definer account user; empty means the owning schema.
    pub definer_user: String,
    /// MySQL definer account host; empty means `%`.
    pub definer_host: String,
    /// Principal id of a MySQL definer when known.
    pub definer_id: u64,
}

#[derive(Debug, Clone)]
pub enum IndexKey {
    Column {
        name: String,
        /// Only the first characters or bytes are indexed.
        prefix: Option<u32>,
    },
    Expression {
        sql: String,
        /// Spacing- and case-insensitive form two spellings of one expression
        /// share.
        canonical: String,
    },
}

/// An index to be built on a table.
#[derive(Debug, Clone)]
pub struct NewIndex {
    /// `None` takes a name from the first key.
    pub name: Option<Label>,
    pub kind: IndexKind,
    pub unique: bool,
    /// The index was declared by a `UNIQUE` constraint inside a table
    /// definition and so also has a constraint row.
    pub declared_constraint: bool,
    /// Keys with their descending flag.
    pub keys: Vec<(IndexKey, bool)>,
    /// Hidden columns of the table that already hold an indexed expression, by
    /// its canonical form.
    pub existing_expressions: Vec<(String, String)>,
    pub attributes: IndexAttributes,
}

#[derive(Debug, Clone)]
pub struct CreateIndex {
    pub table: ObjectTarget,
    pub if_not_exists: bool,
    pub index: NewIndex,
}

#[derive(Debug, Clone)]
pub enum ColumnEdit {
    NotNull,
    Null,
    Default(String),
    DropDefault,
}

#[derive(Debug, Clone)]
pub struct ColumnChange {
    pub name: String,
    pub data_type: Option<DataType>,
    pub declared_type: Option<String>,
    pub edits: Vec<ColumnEdit>,
    pub default_on_null: bool,
    /// Replaces the options of the column where the statement declares it anew.
    pub options: Option<ColumnOptions>,
}

/// Where a column goes when not at the end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnPosition {
    First,
    After(String),
}

/// A column declared anew: what the declaration leaves out is gone.
#[derive(Debug, Clone)]
pub struct ColumnRedefinition {
    pub change: ColumnChange,
    /// The new key and spelling of its name.
    pub rename: Option<(String, String)>,
    pub position: Option<ColumnPosition>,
    pub auto_increment: bool,
}

#[derive(Debug, Clone)]
pub enum AlterOperation {
    AddColumn {
        column: TableColumn,
        constraints: Vec<TableConstraint>,
        if_not_exists: bool,
        position: Option<ColumnPosition>,
        /// Stored rows of a mandatory column without a default get the zero
        /// value of its type instead of making the statement fail.
        implicit_default: bool,
    },
    RedefineColumn(Box<ColumnRedefinition>),
    /// The next generated key is this one, or the one after the largest stored.
    RestartKeys(i64),
    /// Drop an index of this table by its name, whatever made it.
    DropIndex(String),
    RenameIndex {
        from: String,
        to: Label,
    },
    SetIndexVisible {
        name: String,
        visible: bool,
    },
    SetColumnVisible {
        name: String,
        visible: bool,
    },
    SetOptions(TableOptions),
    AddConstraint(TableConstraint),
    DropColumns {
        names: Vec<String>,
        if_exists: bool,
        cascade: bool,
    },
    SetUnused {
        names: Vec<String>,
        cascade: bool,
    },
    DropConstraint {
        name: String,
        if_exists: bool,
        cascade: bool,
    },
    DropPrimaryKey {
        cascade: bool,
    },
    SetConstraintState {
        name: String,
        state: ConstraintState,
    },
    ValidateConstraint(String),
    ModifyColumn(ColumnChange),
    RenameColumn {
        from: String,
        to: String,
        spelling: String,
    },
    RenameTable(NewObject),
}

#[derive(Debug, Clone)]
pub struct AlterTable {
    pub table: ObjectTarget,
    pub operations: Vec<AlterOperation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropKind {
    Table,
    MaterializedView,
    View,
    Index,
    Sequence,
}

#[derive(Debug, Clone)]
pub struct DropObjects {
    pub kind: DropKind,
    pub targets: Vec<ObjectTarget>,
    pub if_exists: bool,
    /// Drop the foreign keys other tables hold on a dropped table.
    pub cascade: bool,
    /// Drop session-local temporary tables, not shared catalog definitions.
    pub session_temporary: bool,
}

/// A bound `ALTER SEQUENCE` option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceChange {
    Increment(i64),
    /// `None` restores the default bound for the sequence's direction.
    MinValue(Option<i64>),
    MaxValue(Option<i64>),
    Cycle(bool),
    Cache(i64),
}

/// The table or view a trigger is declared on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateProgramUnit {
    pub or_replace: bool,
    pub kind: ProgramUnitKind,
    pub target: ObjectTarget,
    pub source: String,
    pub rights: RightsPolicy,
    pub references: Vec<(String, String)>,
    /// The schema unqualified names of the unit resolve in.
    pub name_scope: String,
    /// No relation and no other kind of callable unit may have the name.
    pub exclusive_name: bool,
    /// Times left at zero are set when the unit is stored.
    pub attributes: trixdb_catalog::UnitAttributes,
    /// Other units of which only the attributes change with this one, such as
    /// the triggers a new one is placed before.
    pub reordered: Vec<(String, trixdb_catalog::UnitAttributes)>,
    /// The unit this one takes the place of under a new name.
    pub renamed_from: Option<ObjectTarget>,
}

/// One schema change, resolved against the catalog cut it was compiled on.
#[derive(Debug, Clone)]
pub enum SchemaCommand {
    CreateTable(Box<CreateTable>),
    CreateView(Box<CreateView>),
    CreateIndex(Box<CreateIndex>),
    CreateSequence(CreateSequence),
    CreateSynonym {
        or_replace: bool,
        public: bool,
        name: ObjectTarget,
        target: ObjectTarget,
    },
    CreateProgramUnit(Box<CreateProgramUnit>),
    AlterTable(AlterTable),
    AlterSequence {
        target: ObjectTarget,
        changes: Vec<SequenceChange>,
    },
    RenameTables(Vec<RenameTable>),
    Truncate(TruncateTable),
    DropObjects(DropObjects),
    DropPartitions {
        table: ObjectTarget,
        partitions: Vec<String>,
        if_exists: bool,
    },
    DropSynonym {
        public: bool,
        if_exists: bool,
        name: ObjectTarget,
    },
    DropProgramUnit {
        kind: ProgramUnitKind,
        target: ObjectTarget,
        /// See [`CreateProgramUnit::reordered`].
        reordered: Vec<(String, trixdb_catalog::UnitAttributes)>,
    },
    /// Enable or disable an existing trigger.
    AlterTrigger {
        target: ObjectTarget,
        disabled: bool,
    },
    CommentOnTable {
        target: ObjectTarget,
        comment: String,
    },
    CommentOnColumn {
        table: ObjectTarget,
        column: String,
        comment: String,
    },
    /// The object exists and the statement said `IF NOT EXISTS`.
    AlreadyExists,
}

/// `LOCK TABLE`: a transaction-duration lock, not a definition change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockTables {
    pub tables: Vec<ObjectTarget>,
    pub exclusive: bool,
    /// `None` waits for the engine's default lock timeout.
    pub wait_seconds: Option<u64>,
    pub nowait: bool,
}

/// One table named by MySQL `LOCK TABLES`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTableLock {
    pub schema: String,
    pub name: String,
    /// `WRITE` when true, `READ` when false.
    pub write: bool,
}

/// MySQL `LOCK TABLES`: session-duration table locks replacing the session's
/// current table-lock set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLockTables {
    pub tables: Vec<SessionTableLock>,
}

/// Tables one stored definition reads, as resolved names.
pub type DefinitionTables = BTreeSet<(String, String)>;

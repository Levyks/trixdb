//! Typed schema commands. The frontend resolves names, types, stored text and
//! vendor options; the engine validates them against the statement's catalog
//! cut, writes the catalog and maintains the data they describe.
//!
//! Stored expressions travel as text because text is what the catalog keeps.
//! The engine binds them through [`crate::Compiler::bind_definition`] once the
//! table they belong to is known.

use std::collections::BTreeSet;

use trixdb_catalog::{
    ColumnDef, DeleteRule, IdentityGeneration, ProgramUnitKind, RightsPolicy, TempTableScope,
};
use trixdb_core::{ConstraintState, DataType, IntervalUnit};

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
        name: Option<String>,
        columns: Vec<String>,
        state: ConstraintState,
    },
    Unique {
        name: Option<String>,
        columns: Vec<String>,
        state: ConstraintState,
    },
    /// A non-unique index declared inside the table.
    Index {
        name: Option<String>,
        columns: Vec<String>,
    },
    Check {
        name: Option<String>,
        /// Set for a column-level constraint, which may only read its column.
        column: Option<String>,
        sql: String,
        state: ConstraintState,
    },
    ForeignKey {
        name: Option<String>,
        columns: Vec<String>,
        parent: ObjectTarget,
        /// Empty references the parent's primary key.
        parent_columns: Vec<String>,
        on_delete: DeleteRule,
        state: ConstraintState,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialPartition {
    pub name: String,
    pub high_bound: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partitioning {
    pub column: String,
    pub interval_unit: IntervalUnit,
    pub interval_count: u32,
    pub retention: Option<(IntervalUnit, u32)>,
    pub initial: Vec<InitialPartition>,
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
    pub columns: Vec<TableColumn>,
    pub constraints: Vec<TableConstraint>,
    pub partitioning: Option<Partitioning>,
    pub source: TableSource,
}

#[derive(Debug, Clone)]
pub struct CreateView {
    pub name: NewObject,
    pub or_replace: bool,
    pub if_not_exists: bool,
    pub columns: Vec<ColumnDef>,
    pub query_sql: String,
}

#[derive(Debug, Clone)]
pub enum IndexKey {
    Column(String),
    Expression {
        sql: String,
        /// Spacing- and case-insensitive form two spellings of one expression
        /// share.
        canonical: String,
    },
}

#[derive(Debug, Clone)]
pub struct CreateIndex {
    pub name: NewObject,
    pub table: ObjectTarget,
    pub unique: bool,
    pub if_not_exists: bool,
    /// Keys with their descending flag.
    pub keys: Vec<(IndexKey, bool)>,
    /// Hidden columns of `table` that already hold an indexed expression, by
    /// its canonical form.
    pub existing_expressions: Vec<(String, String)>,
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

/// Tables one stored definition reads, as resolved names.
pub type DefinitionTables = BTreeSet<(String, String)>;

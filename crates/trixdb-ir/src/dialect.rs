//! Compile-time dialect semantics value types shared across frontends and planner (G14, T13).

use trixdb_core::{Dialect, IsolationLevel};

use crate::NullPlacement;

/// String concatenation NULL behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConcatMode {
    EmptyIfOneNull,
    PropagateNull,
}

/// UNIQUE constraint NULL participation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UniqueNulls {
    ExemptAllNull,
    ExemptAnyNull,
}

/// Zero-based bind-parameter slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ParamSlot(pub u32);

/// Semantic version of the dialect implementation.
pub const SEMANTICS_VERSION: u32 = 1;

/// Complete compile-time dialect semantics consumed as plain values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DialectSemantics {
    pub dialect: Dialect,
    pub null_ordering_ascending: NullPlacement,
    pub null_ordering_descending: NullPlacement,
    pub concat: ConcatMode,
    pub unique_nulls: UniqueNulls,
    pub empty_string_as_null: bool,
    /// The isolation level a session starts with.
    pub default_isolation: IsolationLevel,
    /// `DATE` literals and clock values are described as `DATE`.
    pub date_values_are_date: bool,
    /// `@name` and `@@name` read session variables.
    pub variables: bool,
    /// Sequences and their pseudocolumns exist.
    pub sequences: bool,
    /// Hierarchical queries (`CONNECT BY`).
    pub connect_by: bool,
    /// `DUAL`, `ROWNUM` and a query without `FROM` read one row.
    pub implicit_dual: bool,
    /// `ROWID` names the row address.
    pub rowid_pseudocolumn: bool,
    /// `(+)` marks an outer join.
    pub outer_join_operator: bool,
    /// A `NATURAL` join key cannot be qualified.
    pub natural_join_key_unqualified: bool,
    /// `*` headings keep the declared spelling.
    pub star_keeps_spelling: bool,
    /// An unaliased expression is headed by its squeezed upper-case text.
    pub source_text_headings: bool,
    /// Columns keep the declared type spelling.
    pub keeps_declared_types: bool,
    /// Inferred view column names are upper-cased.
    pub upper_cases_view_columns: bool,
    /// Inferred names keep their spelling and resolve by the shared fold.
    pub folds_inferred_names: bool,
    /// `AUTO_INCREMENT` column option.
    pub auto_increment: bool,
    /// `UPDATE` and `DELETE` take `ORDER BY` and `LIMIT`.
    pub ordered_dml: bool,
    /// `SET` assignments see the ones to their left.
    pub sequential_assignment: bool,
    /// `UPDATE` reports rows changed rather than rows matched.
    pub counts_changed_rows: bool,
    /// Uniqueness is checked at the end of the statement.
    pub deferred_uniqueness: bool,
    /// `ON DUPLICATE KEY UPDATE`, `REPLACE` and `INSERT IGNORE`.
    pub upsert_syntax: bool,
    /// The vendor DDL grammar handled outside the parser.
    pub oracle_ddl: bool,
    /// `SET`, `USE`, `SHOW` and `DESCRIBE` session statements.
    pub session_commands: bool,
    /// `START TRANSACTION` and `SET autocommit`.
    pub explicit_transactions: bool,
    /// `SET TRANSACTION` accepts `READ ONLY` and `SERIALIZABLE`.
    pub strict_transaction_modes: bool,
    /// Generated placeholders are spelled `:n` rather than `?`.
    pub numbered_binds: bool,
    /// A backslash escapes inside a string literal.
    pub backslash_escapes: bool,
}

impl DialectSemantics {
    /// Default `ORDER BY` NULL placement when the statement names none.
    pub fn nulls_first(&self, desc: bool) -> bool {
        let placement = if desc {
            self.null_ordering_descending
        } else {
            self.null_ordering_ascending
        };
        placement == NullPlacement::First
    }
}

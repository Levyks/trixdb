//! Compile-time dialect semantics value types shared across frontends and planner (G14, T13).

use trixdb_core::{Dialect, IsolationLevel, UniqueNulls};

use crate::NullPlacement;
use crate::expr::NullabilityRule;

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
    /// A `NATURAL` join key cannot be qualified.
    pub natural_join_key_unqualified: bool,
    /// `*` headings keep the declared spelling.
    pub star_keeps_spelling: bool,
    /// An unaliased expression is headed by its squeezed upper-case text.
    pub source_text_headings: bool,
    /// Inferred view column names are upper-cased.
    pub upper_cases_view_columns: bool,
    /// Inferred names keep their spelling and resolve by the shared fold.
    pub folds_inferred_names: bool,
    /// `UPDATE` and `DELETE` take `ORDER BY` and `LIMIT`.
    pub ordered_dml: bool,
    /// The victim of a deadlock loses its whole transaction, not the statement.
    pub deadlock_ends_transaction: bool,
    /// A row limit clamps negative counts to zero, cuts fractions off and reads
    /// `NULL` as no rows, instead of refusing them.
    pub clamps_row_limit: bool,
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
    /// A primary key gives its columns a `NOT NULL` of their own, which
    /// outlives the key and is copied with the column.
    pub key_declares_not_null: bool,
    /// A numeric literal with more digits than a number holds is rounded
    /// rather than refused.
    pub rounds_long_literals: bool,
    /// `CUME_DIST`, `PERCENT_RANK` and `RATIO_TO_REPORT` are exact numbers.
    pub exact_window_fractions: bool,
    pub nullability: NullabilityRule,
    /// `SELECT DISTINCT` may be ordered by a value the list does not hold.
    pub distinct_orders_by_unselected: bool,
    /// A subquery in the select list of an aggregate query needs `GROUP BY`.
    pub grouped_list_subqueries: bool,
    /// Ranking functions and frames need a window `ORDER BY`.
    pub windows_need_order: bool,
    /// `GROUPS` frames, `IGNORE NULLS` and `DISTINCT` aggregates over windows.
    pub extended_windows: bool,
    /// A named window may build on one defined after it.
    pub windows_refer_ahead: bool,
    /// `FOR UPDATE OF` names columns, only table rows can be locked, and the
    /// rows of an inline view count as those of its tables. Otherwise it names
    /// tables, any query may lock what it reads, and an inline view keeps its
    /// rows unlocked.
    pub locks_by_column: bool,
    /// Set operations convert columns of unrelated types to text.
    pub set_operations_convert: bool,
    /// Recursive `WITH` may drop duplicates and stop at a row limit, and runs
    /// to a depth the session sets.
    pub bounded_recursion: bool,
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

/// Oracle compile-time semantics, shared by the parser-free engine and the
/// Oracle frontend profile.
pub const ORACLE_SEMANTICS: DialectSemantics = DialectSemantics {
    dialect: Dialect::Oracle,
    null_ordering_ascending: NullPlacement::Last,
    null_ordering_descending: NullPlacement::First,
    unique_nulls: UniqueNulls::ExemptAllNull,
    empty_string_as_null: true,
    default_isolation: IsolationLevel::ReadCommitted,
    date_values_are_date: true,
    variables: false,
    sequences: true,
    connect_by: true,
    implicit_dual: true,
    natural_join_key_unqualified: true,
    star_keeps_spelling: false,
    source_text_headings: true,
    upper_cases_view_columns: true,
    folds_inferred_names: false,
    ordered_dml: false,
    deadlock_ends_transaction: false,
    clamps_row_limit: true,
    sequential_assignment: false,
    counts_changed_rows: false,
    deferred_uniqueness: true,
    upsert_syntax: false,
    oracle_ddl: true,
    session_commands: false,
    explicit_transactions: false,
    strict_transaction_modes: true,
    numbered_binds: true,
    backslash_escapes: false,
    key_declares_not_null: false,
    rounds_long_literals: true,
    exact_window_fractions: true,
    nullability: NullabilityRule::Columns,
    distinct_orders_by_unselected: false,
    grouped_list_subqueries: true,
    windows_need_order: true,
    extended_windows: true,
    windows_refer_ahead: false,
    locks_by_column: true,
    set_operations_convert: false,
    bounded_recursion: false,
};

/// MySQL compile-time semantics, shared by the parser-free engine and the
/// MySQL frontend profile.
pub const MYSQL_SEMANTICS: DialectSemantics = DialectSemantics {
    dialect: Dialect::MySql,
    null_ordering_ascending: NullPlacement::First,
    null_ordering_descending: NullPlacement::Last,
    unique_nulls: UniqueNulls::ExemptAnyNull,
    empty_string_as_null: false,
    default_isolation: IsolationLevel::RepeatableRead,
    date_values_are_date: false,
    variables: true,
    sequences: false,
    connect_by: false,
    implicit_dual: false,
    natural_join_key_unqualified: false,
    star_keeps_spelling: true,
    source_text_headings: false,
    upper_cases_view_columns: false,
    folds_inferred_names: true,
    ordered_dml: true,
    deadlock_ends_transaction: true,
    clamps_row_limit: false,
    sequential_assignment: true,
    counts_changed_rows: true,
    deferred_uniqueness: false,
    upsert_syntax: true,
    oracle_ddl: false,
    session_commands: true,
    explicit_transactions: true,
    strict_transaction_modes: false,
    numbered_binds: false,
    backslash_escapes: true,
    key_declares_not_null: true,
    rounds_long_literals: false,
    exact_window_fractions: false,
    nullability: NullabilityRule::Operands,
    distinct_orders_by_unselected: true,
    grouped_list_subqueries: false,
    windows_need_order: false,
    extended_windows: false,
    windows_refer_ahead: true,
    locks_by_column: false,
    set_operations_convert: true,
    bounded_recursion: true,
};

impl DialectSemantics {
    /// The same dialect as `release` of it behaves.
    pub fn at(self, release: trixdb_core::Release) -> Self {
        match release {
            trixdb_core::Release::Current => self,
            trixdb_core::Release::Oracle11 => Self {
                distinct_orders_by_unselected: true,
                ..self
            },
        }
    }
}

/// Semantics for `dialect`, without parser or frontend dispatch.
pub fn semantics_for(dialect: Dialect) -> DialectSemantics {
    match dialect {
        Dialect::Oracle => ORACLE_SEMANTICS,
        Dialect::MySql => MYSQL_SEMANTICS,
    }
}

/// Fold an already textual, unquoted identifier to its canonical lookup key.
pub fn fold_unquoted(name: &str, _dialect: Dialect) -> String {
    name.to_uppercase()
}

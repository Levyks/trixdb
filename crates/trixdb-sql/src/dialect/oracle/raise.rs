//! Constructors for conditions that exist in the Oracle language only.
//!
//! Shared binder and executor code that implements an Oracle-only construct
//! (virtual columns, MERGE, window-function placement, hierarchical queries,
//! constraint-definition rules) names the condition here instead of writing a
//! vendor number. The result is the frontend-owned raw [`DbError::Oracle`]:
//! the Oracle renderer passes it through and the MySQL renderer wraps it in a
//! defined generic error. Conditions both languages can raise do not belong
//! here; they are structured [`DbError`] variants rendered by each frontend.

use trixdb_core::DbError;

fn ora(code: u32, message: impl Into<String>) -> DbError {
    DbError::Oracle {
        code,
        message: message.into(),
    }
}

// Constraint definition (CREATE TABLE).
pub fn constraint_name_in_use() -> DbError {
    ora(2264, "name already used by an existing constraint")
}
pub fn check_subquery() -> DbError {
    ora(2251, "subquery not allowed here")
}
pub fn check_system_variable() -> DbError {
    ora(2436, "date or system variable wrongly specified")
}
pub fn check_other_column() -> DbError {
    ora(2438, "column check constraint cannot reference other columns")
}
pub fn foreign_key_action() -> DbError {
    ora(905, "missing keyword")
}
pub fn foreign_key_parent_without_key() -> DbError {
    ora(2268, "referenced table does not have a primary key")
}
pub fn foreign_key_column_count() -> DbError {
    ora(
        2256,
        "number of referencing columns must match referenced columns",
    )
}
pub fn foreign_key_no_matching_key() -> DbError {
    ora(2270, "no matching unique or primary key for this column-list")
}
pub fn foreign_key_type_mismatch() -> DbError {
    ora(2267, "column type incompatible with referenced column type")
}

// Generated and virtual columns.
pub fn virtual_column_update() -> DbError {
    ora(54017, "UPDATE operation disallowed on virtual columns")
}
pub fn virtual_column_insert() -> DbError {
    ora(54013, "INSERT operation disallowed on virtual columns")
}
pub fn identity_always_update() -> DbError {
    ora(32796, "cannot update a generated always identity column")
}
pub fn identity_always_insert() -> DbError {
    ora(32795, "cannot insert into a generated always identity column")
}

// MERGE.
pub fn merge_updates_on_column(column: &str) -> DbError {
    ora(
        38104,
        format!("Columns referenced in the ON Clause cannot be updated: {column}"),
    )
}
pub fn merge_unstable_rows() -> DbError {
    ora(30926, "unable to get a stable set of rows in the source tables")
}

// Hierarchical queries.
pub fn siblings_order_requires_connect_by() -> DbError {
    ora(976, "ORDER SIBLINGS BY requires CONNECT BY")
}
pub fn hierarchy_function_requires_connect_by() -> DbError {
    ora(30002, "SYS_CONNECT_BY_PATH and CONNECT_BY_ROOT require CONNECT BY")
}
pub fn sys_connect_by_path_arguments() -> DbError {
    ora(909, "invalid number of arguments to SYS_CONNECT_BY_PATH")
}
pub fn sys_connect_by_path_separator() -> DbError {
    ora(30003, "the SYS_CONNECT_BY_PATH separator must be a literal")
}

// Grouping and aliases.
pub fn select_not_grouped() -> DbError {
    ora(979, "SELECT expression must be grouped or wrapped in an aggregate function")
}
pub fn having_not_grouped() -> DbError {
    ora(979, "HAVING expression must be grouped or wrapped in an aggregate function")
}
pub fn alias_column_count() -> DbError {
    ora(32038, "number of column names does not match the query")
}
pub fn ambiguous_column(name: &str) -> DbError {
    ora(918, format!("ambiguous column reference `{name}`"))
}
pub fn join_column_qualifier(natural: bool) -> DbError {
    if natural {
        ora(25155, "column used in NATURAL join cannot have qualifier")
    } else {
        ora(25154, "column part of USING clause cannot have qualifier")
    }
}

// Functions and window functions.
pub fn function_argument_count(name: &str) -> DbError {
    ora(909, format!("invalid number of arguments to {name}"))
}
pub fn percentile_fraction(name: &str) -> DbError {
    ora(30493, format!("{name} takes a constant between 0 and 1"))
}
pub fn window_not_allowed() -> DbError {
    ora(30483, "window functions are not allowed here")
}
pub fn window_frame(message: &str) -> DbError {
    ora(30486, message)
}
pub fn window_requires_order(name: &str) -> DbError {
    ora(30485, format!("{name} requires ORDER BY in the window specification"))
}
pub fn currval_before_nextval(schema: &str, name: &str) -> DbError {
    ora(8002, format!("CURRVAL before NEXTVAL for sequence {schema}.{name}"))
}
pub fn pivot_aggregate() -> DbError {
    ora(56902, "expect aggregate function inside pivot operation")
}

// Session and storage objects.
pub fn recursive_sql_depth(limit: usize) -> DbError {
    ora(36, format!("maximum number of recursive SQL levels ({limit}) exceeded"))
}
pub fn set_transaction_not_first() -> DbError {
    ora(1453, "SET TRANSACTION must be first statement of transaction")
}
pub fn materialized_view_missing(schema: &str, object: &str) -> DbError {
    ora(23401, format!("materialized view \"{schema}\".\"{object}\" does not exist"))
}

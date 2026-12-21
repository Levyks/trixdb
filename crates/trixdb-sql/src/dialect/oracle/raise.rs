//! Constructors for conditions that exist in the Oracle language only and are
//! raised by Oracle-language code: Oracle DDL, PL/SQL, session statements and
//! account management. The result is the frontend-owned raw
//! [`DbError::Oracle`]: the Oracle renderer passes it through and the MySQL
//! renderer wraps it in a defined generic error.
//!
//! Shared modules (constraints, DML, binder, planner, evaluator, executor)
//! must not call these: a condition they detect is a structured [`DbError`]
//! variant that each renderer maps. A repository test enforces this.

use trixdb_core::DbError;

fn ora(code: u32, message: impl Into<String>) -> DbError {
    DbError::Oracle {
        code,
        message: message.into(),
    }
}

/// A clause or name an older release does not have, with the number and text it
/// gives there.
pub fn refused(code: u32, message: &str) -> DbError {
    ora(code, message)
}

// Session and storage objects.
pub fn set_transaction_not_first() -> DbError {
    ora(
        1453,
        "SET TRANSACTION must be first statement of transaction",
    )
}
pub fn materialized_view_missing(schema: &str, object: &str) -> DbError {
    ora(
        23401,
        format!("materialized view \"{schema}\".\"{object}\" does not exist"),
    )
}

// Oracle-only DDL rules.
pub fn package_without_specification(package: &str) -> DbError {
    ora(4067, format!("package {package} has no specification"))
}
pub fn trigger_type_for_object(on_view: bool) -> DbError {
    if on_view {
        ora(25001, "cannot create this trigger type on views")
    } else {
        ora(25000, "INSTEAD OF triggers may only be defined on views")
    }
}
pub fn statistics_unavailable(schema: &str, name: &str) -> DbError {
    ora(
        20000,
        format!(
            "Unable to analyze TABLE \"{schema}\".\"{name}\", insufficient privileges or does not exist"
        ),
    )
}

// Schema statement grammar.
pub fn invalid_table_name() -> DbError {
    ora(903, "invalid table name")
}
pub fn missing_left_parenthesis() -> DbError {
    ora(906, "missing left parenthesis")
}
pub fn missing_right_parenthesis() -> DbError {
    ora(907, "missing right parenthesis")
}
pub fn invalid_option() -> DbError {
    ora(922, "missing or invalid option")
}
pub fn missing_or_invalid_integer() -> DbError {
    ora(2017, "integer value required")
}
pub fn invalid_number_syntax() -> DbError {
    ora(1722, "invalid number")
}
pub fn missing_expression() -> DbError {
    ora(936, "missing expression")
}
pub fn missing_string() -> DbError {
    ora(1780, "string literal required")
}
pub fn missing_identifier() -> DbError {
    ora(931, "missing identifier")
}
pub fn invalid_lock_mode() -> DbError {
    ora(
        1737,
        "valid modes: [ROW] SHARE, [[SHARE] ROW] EXCLUSIVE, SHARE UPDATE",
    )
}
pub fn invalid_constraint_name() -> DbError {
    ora(2250, "missing or invalid constraint name")
}
pub fn missing_constraint_specification() -> DbError {
    ora(2253, "constraint specification not allowed here")
}
pub fn constraint_not_deferrable() -> DbError {
    ora(2447, "cannot defer a constraint that is not deferrable")
}
pub fn no_such_constraint() -> DbError {
    ora(2448, "constraint does not exist")
}
pub fn duplicate_null_specification() -> DbError {
    ora(
        2258,
        "duplicate or conflicting NULL and/or NOT NULL specifications",
    )
}
pub fn duplicate_key_specification() -> DbError {
    ora(2259, "duplicate UNIQUE/PRIMARY KEY specifications")
}
pub fn key_already_declared() -> DbError {
    ora(
        2261,
        "such unique or primary key already exists in the table",
    )
}
pub fn missing_data_type() -> DbError {
    ora(2263, "need to specify the datatype for this column")
}
pub fn invalid_alter_table_option() -> DbError {
    ora(1735, "invalid ALTER TABLE option")
}
pub fn no_alter_table_option() -> DbError {
    ora(2210, "no options specified for ALTER TABLE")
}
pub fn invalid_alter_index_option() -> DbError {
    ora(
        2243,
        "invalid ALTER INDEX or ALTER MATERIALIZED VIEW option",
    )
}
pub fn index_organized_without_key() -> DbError {
    ora(25175, "no PRIMARY KEY constraint found")
}
pub fn invalid_sequence_name() -> DbError {
    ora(2277, "invalid sequence name")
}
pub fn no_alter_sequence_option() -> DbError {
    ora(2286, "no options specified for ALTER SEQUENCE")
}
pub fn single_identity_column() -> DbError {
    ora(30669, "table can have only one identity column")
}
pub fn identity_column_type() -> DbError {
    ora(30675, "identity column must be a numeric type")
}
pub fn unexpected_column_item() -> DbError {
    ora(3099, "unexpected item in a column definition")
}
pub fn missing_keyword(word: &str) -> DbError {
    ora(2000, format!("missing {word} keyword"))
}
pub fn duplicate_sequence_option(option: &str) -> DbError {
    ora(
        2278,
        format!("duplicate or conflicting {option} specifications"),
    )
}

// Declared types.
pub fn number_precision_out_of_range() -> DbError {
    ora(
        1727,
        "numeric precision specifier is out of range (1 to 38)",
    )
}
pub fn number_scale_out_of_range() -> DbError {
    ora(1728, "numeric scale specifier is out of range (-84 to 127)")
}
pub fn float_precision_out_of_range() -> DbError {
    ora(1724, "floating point precision is out of range (1 to 126)")
}
pub fn zero_length_column() -> DbError {
    ora(1723, "zero-length columns are not allowed")
}
pub fn length_too_long() -> DbError {
    ora(910, "specified length too long for its datatype")
}
pub fn missing_length() -> DbError {
    ora(906, "missing left parenthesis")
}
pub fn datetime_precision_out_of_range() -> DbError {
    ora(30088, "datetime/interval precision is out of range")
}
pub fn invalid_datatype() -> DbError {
    ora(902, "invalid datatype")
}

// Builtin calls.
pub fn mixed_intervals() -> DbError {
    ora(30081, "invalid data type for datetime/interval arithmetic")
}
pub fn unknown_function(name: &str) -> DbError {
    ora(904, format!("\"{name}\": invalid identifier"))
}
pub fn trim_set_too_long() -> DbError {
    ora(30001, "trim set should have only one character")
}
pub fn not_enough_arguments(function: &str) -> DbError {
    ora(938, format!("not enough arguments for function {function}"))
}
pub fn too_many_arguments(function: &str) -> DbError {
    ora(939, format!("too many arguments for function {function}"))
}

// PL/SQL runtime and compile conditions. These exist only in the Oracle
// procedural language; named exceptions map to the numbers below.
pub fn application_error(code: u32, message: impl Into<String>) -> DbError {
    ora(code, message)
}
pub fn application_error_out_of_range(code: i64) -> DbError {
    ora(
        21000,
        format!("error number argument to raise_application_error of {code} is out of range"),
    )
}
pub fn metadata_object_not_found(kind: &str, schema: &str, name: &str) -> DbError {
    ora(
        31603,
        format!("object \"{name}\" of type {kind} not found in schema \"{schema}\""),
    )
}
pub fn not_a_valid_subprogram(name: &str) -> DbError {
    ora(
        6576,
        format!("not a valid function or procedure name: {name}"),
    )
}
pub fn plsql_value_error(detail: impl std::fmt::Display) -> DbError {
    ora(6502, format!("PL/SQL: numeric or value error{detail}"))
}
pub fn plsql_null_assigned_to_not_null() -> DbError {
    ora(
        6502,
        "PL/SQL: numeric or value error: NULL cannot be assigned to a NOT NULL variable",
    )
}
pub fn plsql_null_dynamic_sql(what: &str) -> DbError {
    ora(6502, format!("{what} is NULL"))
}
pub fn case_not_found() -> DbError {
    ora(6592, "CASE not found while executing CASE statement")
}
pub fn invalid_cursor(message: impl Into<String>) -> DbError {
    ora(1001, message)
}
pub fn cursor_already_open(message: impl Into<String>) -> DbError {
    ora(6511, message)
}
pub fn no_data_found() -> DbError {
    ora(1403, "no data found")
}
pub fn too_many_rows() -> DbError {
    ora(
        1422,
        "exact fetch returns more than requested number of rows",
    )
}
pub fn invalid_current_row() -> DbError {
    ora(1410, "invalid ROWID / no current row for WHERE CURRENT OF")
}
pub fn user_exception_with_code(code: u32, name: &str) -> DbError {
    ora(code, format!("user-defined exception ({name})"))
}
pub fn unhandled_user_exception(name: &str) -> DbError {
    ora(
        6510,
        format!("PL/SQL: unhandled user-defined exception ({name})"),
    )
}
pub fn function_returned_without_value() -> DbError {
    ora(6503, "PL/SQL: Function returned without value")
}
pub fn subprogram_nesting_depth() -> DbError {
    ora(6512, "PL/SQL: maximum subprogram nesting depth exceeded")
}
/// A PLS-nnnnn compile diagnostic, reported under ORA-06550.
pub fn pls_error(message: impl Into<String>) -> DbError {
    ora(6550, message)
}
pub fn invalid_number_exception() -> DbError {
    ora(1722, "invalid number")
}

/// Append `label` to a frontend error raised inside a stored definition, at
/// most `limit` times. Other conditions pass through unchanged.
pub fn in_definition(error: DbError, label: &str, limit: usize) -> DbError {
    match error {
        DbError::Oracle { code, message } if message.matches(" in definition ").count() < limit => {
            ora(code, format!("{message} in definition {label}"))
        }
        other => other,
    }
}

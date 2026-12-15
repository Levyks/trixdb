//! MySQL rendering of engine conditions.
//!
//! A total function from (condition, context, profile) to a [`Diagnostic`].
//! MySQL numbers, SQLSTATE values and wording live here and only here;
//! nothing in this file reads an Oracle number. A raw Oracle-language error
//! crossing to a MySQL client becomes a defined generic error (1105) that
//! carries the nested cause text, never a guessed number.

use trixdb_core::{
    DbError, Diagnostic, Fault, FaultContext, ForeignKeyRef, RangeDomain, StaleReason, Vendor,
};

/// Mode inputs of the MySQL renderer. Empty today: strict-versus-warning
/// decisions are made during binding and execution, not while rendering.
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct MysqlProfile;

/// Render a fault for a MySQL client.
pub fn render(fault: &Fault, profile: &MysqlProfile) -> Diagnostic {
    diagnose(&fault.condition, &fault.context, profile)
}

/// Render a condition surfaced in `context` for a MySQL client.
pub fn diagnose(error: &DbError, context: &FaultContext, _profile: &MysqlProfile) -> Diagnostic {
    // MySQL numbers rows from one in message text; the context is zero-based.
    let row = context.row.map_or(1, |row| row + 1);
    let (code, text) = classify(error, row);
    Diagnostic {
        vendor: Vendor::Mysql,
        code: u32::from(code),
        state: Some(sqlstate(code)),
        text,
    }
}

/// The MySQL number of a condition surfaced at the first row.
pub fn code(error: &DbError) -> u16 {
    classify(error, 1).0
}

/// SQLSTATE of each number this renderer can emit.
pub fn sqlstate(code: u16) -> &'static str {
    match code {
        1064 | 1142 | 1141 | 1235 | 1049 | 1110 => "42000",
        1146 | 1051 => "42S02",
        1050 => "42S01",
        1054 => "42S22",
        1062 | 1048 | 1451 | 1452 => "23000",
        1213 => "40001",
        1045 => "28000",
        1317 => "70100",
        1242 | 1241 | 1222 => "21000",
        1136 => "21S01",
        1406 => "22001",
        1264 | 1690 => "22003",
        1365 => "22012",
        1292 => "22007",
        _ => "HY000",
    }
}

fn quote(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn quote_list(names: &[String]) -> String {
    names.iter().map(|n| quote(n)).collect::<Vec<_>>().join(", ")
}

fn fk_detail(fk: &ForeignKeyRef) -> String {
    format!(
        "{}.{}, CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({})",
        quote(&fk.child_schema),
        quote(&fk.child_table),
        quote(&fk.constraint),
        quote_list(&fk.child_columns),
        quote(&fk.parent_table),
        quote_list(&fk.parent_columns),
    )
}

fn generic(cause: String) -> (u16, String) {
    (1105, cause)
}

fn classify(error: &DbError, row: u64) -> (u16, String) {
    let plain = |code: u16| (code, error.to_string());
    match error {
        DbError::Syntax(_) => plain(1064),
        DbError::TableNotFound(_) => plain(1146),
        DbError::DropTargetMissing(name) => (1051, format!("Unknown table '{name}'")),
        DbError::InvalidObject(_) => plain(1356),
        DbError::TableAlreadyExists(_) => plain(1050),
        DbError::ColumnNotFound(_) => plain(1054),
        DbError::UniqueViolation(key) => match (&key.table, key.values.is_empty()) {
            (Some(table), false) => {
                let index = key.index.as_deref().unwrap_or("PRIMARY");
                (
                    1062,
                    format!(
                        "Duplicate entry '{}' for key '{table}.{index}'",
                        key.values.join("-")
                    ),
                )
            }
            _ => plain(1062),
        },
        DbError::NotNullViolation(column) => match &column.column {
            Some(name) => (1048, format!("Column '{name}' cannot be null")),
            None => plain(1048),
        },
        DbError::TypeMismatch(_) => plain(1366),
        DbError::SerializationConflict => plain(1213),
        DbError::ResourceBusy(_) => plain(1205),
        DbError::DeadlockDetected => plain(1213),
        DbError::LockWaitTimeout => plain(1205),
        DbError::Partition(_) => plain(1526),
        DbError::Storage(_) => plain(1105),
        DbError::AuthenticationFailed => plain(1045),
        DbError::CreateSessionDenied(_) => plain(1045),
        DbError::InsufficientPrivileges(_) => plain(1142),
        DbError::UnknownPrincipal(_) => plain(1396),
        DbError::UnknownSchema(_) => plain(1049),
        DbError::NameConflict(_) => plain(1396),
        DbError::NotGranted(_) => plain(1141),
        DbError::Unsupported(_) => plain(1235),
        // Catch-all constraint failures that have no structured condition yet
        // keep the number they have always carried.
        DbError::Constraint(_) => plain(3819),
        DbError::Internal(_) => plain(1105),
        // MySQL has no hierarchical-query execution.
        DbError::ConnectByLoop => plain(1105),
        DbError::CommitOutcomeUnknown { .. } => plain(1105),
        DbError::RecoveryRequired(_) => plain(1105),
        DbError::Cancelled => plain(1317),
        // Kept as the number it has always carried; needs reference evidence
        // (ER_OUTOFMEMORY is 1037 in stock MySQL).
        DbError::ResourceExceeded(_) => plain(1031),
        DbError::SingleRowSubqueryMultiRow => plain(1242),
        DbError::SubqueryTooManyColumns { .. } => plain(1241),
        DbError::SetOperationColumnCount { .. } => plain(1222),
        // MySQL coerces UNION branch types instead of rejecting them.
        DbError::SetOperationTypeMismatch { .. } => plain(1105),
        // MySQL imposes no DISTINCT/ORDER BY selection restriction.
        DbError::DistinctOrderByNotSelected(_) => plain(1105),
        DbError::PlsqlCompile(_) => plain(1064),

        // Frontend-owned raw errors.
        DbError::Mysql { code, .. } => plain(*code),
        // An Oracle-language error has no MySQL number; never guess one.
        DbError::Oracle { .. } => generic(format!("error raised by the Oracle dialect: {error}")),

        // Structured conditions.
        DbError::ForeignKeyParentMissing(fk) => (
            1452,
            format!(
                "Cannot add or update a child row: a foreign key constraint fails ({})",
                fk_detail(fk)
            ),
        ),
        DbError::ForeignKeyChildExists(fk) => (
            1451,
            format!(
                "Cannot delete or update a parent row: a foreign key constraint fails ({})",
                fk_detail(fk)
            ),
        ),
        // ON DELETE SET NULL on a NOT NULL column.
        DbError::SetNullOnNotNull { column, .. } => {
            (1048, format!("Column '{column}' cannot be null"))
        }
        DbError::CheckViolation { constraint, .. } => {
            (3819, format!("Check constraint '{constraint}' is violated."))
        }
        DbError::OutOfRange { domain, column } => match (domain, column) {
            (RangeDomain::IntervalLeading { .. }, _) => generic(error.to_string()),
            (_, Some(column)) => (
                1264,
                format!("Out of range value for column '{column}' at row {row}"),
            ),
            (_, None) => plain(1264),
        },
        // Needs reference evidence for the exact expression text.
        DbError::NumericOverflow { operation } => {
            (1690, format!("value is out of range in '{operation}'"))
        }
        DbError::ValueTooLong { column, .. } => match column {
            Some(column) => (
                1406,
                format!("Data too long for column '{column}' at row {row}"),
            ),
            None => plain(1406),
        },
        // LISTAGG has no MySQL counterpart; GROUP_CONCAT truncates with a
        // warning instead.
        DbError::AggregateOutputTooLong { .. } => generic(error.to_string()),
        DbError::DivisionByZero => (1365, "Division by 0".to_string()),
        // The statement boundary knows the column; the condition alone does
        // not, so the text carries the value only. Needs reference evidence.
        DbError::InvalidNumber { text } => (1366, format!("Incorrect decimal value: '{text}'")),
        DbError::InvalidTemporal { text, .. } => {
            (1292, format!("Truncated incorrect datetime value: '{text}'"))
        }
        // No MySQL number is established for a bucket count; needs evidence.
        DbError::InvalidBucketCount { .. } => generic(error.to_string()),
        DbError::ColumnCountMismatch { .. } => (
            1136,
            format!("Column count doesn't match value count at row {row}"),
        ),
        DbError::DuplicateColumn(name) => (1110, format!("Column '{name}' specified twice")),
        // ER_NEED_REPREPARE.
        DbError::StaleStatement(StaleReason::CatalogChanged { .. })
        | DbError::StaleStatement(StaleReason::ContextChanged) => {
            (1615, "Prepared statement needs to be re-prepared".to_string())
        }
        // No established MySQL number for these two; present behavior kept.
        DbError::StaleStatement(StaleReason::CutMismatch) => plain(1105),
        DbError::WrongEngine(_) => plain(1105),
    }
}

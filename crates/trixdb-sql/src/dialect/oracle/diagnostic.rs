//! Oracle rendering of engine conditions.
//!
//! A total function from (condition, context, profile) to a [`Diagnostic`].
//! Oracle numbers, wording and the absence of a SQLSTATE live here and only
//! here; nothing in this file reads a MySQL number. Adding a [`DbError`]
//! variant fails compilation of this match until a conscious Oracle choice is
//! made.

use trixdb_core::{
    DbError, Diagnostic, Fault, FaultContext, LengthUnit, RangeDomain, StaleReason, TemporalFault,
    Vendor,
};

/// Version and mode inputs of the Oracle renderer. Empty today; every Oracle
/// number below is the one the current profile reports.
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct OracleProfile;

/// Render a fault for an Oracle client.
pub fn render(fault: &Fault, profile: &OracleProfile) -> Diagnostic {
    diagnose(&fault.condition, &fault.context, profile)
}

/// Render a condition surfaced in `context` for an Oracle client.
pub fn diagnose(error: &DbError, _context: &FaultContext, _profile: &OracleProfile) -> Diagnostic {
    // Oracle batch-error offsets are zero-based like the context row, so the
    // row needs no conversion; the TNS protocol reports it separately from the
    // text, not inside it.
    let (code, text) = classify(error);
    Diagnostic {
        vendor: Vendor::Oracle,
        code,
        state: None,
        text,
    }
}

/// The Oracle number of a condition, for the Oracle procedural frontend
/// (`SQLCODE`, named exceptions) and for code that compares numbers.
pub fn code(error: &DbError) -> u32 {
    classify(error).0
}

/// The `SQLERRM` text of a condition: always `ORA-nnnnn: message`.
pub fn sqlerrm(error: &DbError) -> String {
    let (code, text) = classify(error);
    if text.starts_with("ORA-") {
        text
    } else {
        format!("ORA-{code:05}: {text}")
    }
}

fn ora(code: u32, message: impl std::fmt::Display) -> (u32, String) {
    (code, format!("ORA-{code:05}: {message}"))
}

fn classify(error: &DbError) -> (u32, String) {
    let plain = |code: u32| (code, error.to_string());
    match error {
        DbError::Syntax(_) => plain(900),
        DbError::TableNotFound(_) => plain(942),
        DbError::DropTargetMissing(_) => plain(942),
        DbError::InvalidObject(_) => plain(4063),
        DbError::TableAlreadyExists(_) => plain(955),
        DbError::ColumnNotFound(_) => plain(904),
        DbError::UniqueViolation(_) => plain(1),
        DbError::NotNullViolation(_) => plain(1400),
        DbError::TypeMismatch(_) => plain(932),
        DbError::SerializationConflict => plain(8177),
        DbError::ResourceBusy(_) => plain(54),
        DbError::DeadlockDetected => plain(60),
        // Oracle 23ai reports an expired WAIT as ORA-00054, like NOWAIT.
        DbError::LockWaitTimeout => plain(54),
        DbError::Partition(_) => plain(14400),
        DbError::Storage(_) => plain(600),
        DbError::AuthenticationFailed => plain(1017),
        DbError::CreateSessionDenied(_) => plain(1045),
        DbError::InsufficientPrivileges(_) => plain(1031),
        DbError::UnknownPrincipal(_) => plain(1918),
        DbError::UnknownSchema(_) => plain(1435),
        DbError::NameConflict(_) => plain(1920),
        DbError::NotGranted(_) => plain(1927),
        DbError::Unsupported(_) => plain(3001),
        // Catch-all constraint failures that have no structured condition yet
        // (sequence exhaustion and similar); ORA-02290 is the number they have
        // always carried.
        DbError::Constraint(_) => plain(2290),
        DbError::Internal(_) => plain(600),
        DbError::ConnectByLoop => plain(1436),
        // Generic internal-error numbers with reconcile-before-retry text;
        // storage details never reach the client.
        DbError::CommitOutcomeUnknown { .. } => plain(600),
        DbError::RecoveryRequired(_) => plain(600),
        DbError::Cancelled => plain(1013),
        DbError::ResourceExceeded(_) => plain(4030),
        DbError::SingleRowSubqueryMultiRow => plain(1427),
        DbError::SubqueryTooManyColumns { .. } => plain(913),
        DbError::SetOperationColumnCount { .. } => plain(1789),
        DbError::SetOperationTypeMismatch { .. } => plain(1790),
        DbError::DistinctOrderByNotSelected(_) => plain(1791),
        DbError::PlsqlCompile(_) => plain(6550),

        // Frontend-owned raw errors.
        DbError::Oracle { code, .. } => plain(*code),
        // A MySQL-language error has no Oracle number; never guess one.
        DbError::Mysql { .. } => (
            600,
            format!("error raised by the MySQL dialect: {error}"),
        ),

        // Structured conditions.
        DbError::ForeignKeyParentMissing(fk) => ora(
            2291,
            format!(
                "integrity constraint ({}.{}) violated - parent key not found",
                fk.child_schema, fk.constraint
            ),
        ),
        DbError::ForeignKeyChildExists(fk) => ora(
            2292,
            format!(
                "integrity constraint ({}.{}) violated - child record found",
                fk.child_schema, fk.constraint
            ),
        ),
        DbError::SetNullOnNotNull { table, column } => {
            ora(1407, format!("cannot update ({table}.{column}) to NULL"))
        }
        DbError::CheckViolation {
            schema, constraint, ..
        } => ora(
            2290,
            format!("check constraint ({schema}.{constraint}) violated"),
        ),
        DbError::OutOfRange { domain, .. } => match domain {
            RangeDomain::Decimal { .. } => ora(1438, error),
            RangeDomain::Unsigned => ora(
                1438,
                "value out of range for unsigned column",
            ),
            // A declared integer domain created by another frontend has no
            // Oracle type of its own; the NUMBER precision error is the closest
            // vendor condition. Needs reference evidence.
            RangeDomain::DeclaredType { .. } => ora(1438, error),
            RangeDomain::IntervalLeading { .. } => ora(1873, error),
        },
        DbError::NumericOverflow { operation } => ora(1426, format!("numeric overflow: {operation}")),
        DbError::ValueTooLong {
            actual,
            limit,
            unit,
            ..
        } => {
            let _ = unit;
            ora(
                12899,
                format!("value too large for column (actual: {actual}, maximum: {limit})"),
            )
        }
        DbError::AggregateOutputTooLong { .. } => {
            ora(1489, "result of string concatenation is too long")
        }
        DbError::DivisionByZero => ora(1476, "divisor is equal to zero"),
        DbError::InvalidNumber { text } => ora(1722, format!("invalid number `{text}`")),
        DbError::InvalidTemporal { fault, .. } => match fault {
            TemporalFault::NonNumeric => ora(1858, error),
            TemporalFault::YearOutOfRange => ora(1841, error),
            TemporalFault::DayInvalidForMonth => ora(1839, error),
        },
        DbError::InvalidBucketCount { .. } => ora(30483, "window bucket count must be positive"),
        DbError::ColumnCountMismatch { found, expected } => {
            if found < expected {
                ora(947, "not enough values")
            } else {
                ora(913, "too many values")
            }
        }
        DbError::DuplicateColumn(name) => ora(957, format!("duplicate column name {name}")),
        // Prepared-statement staleness keeps the numbers it has always
        // carried; no vendor reference exists for a dedicated Oracle number.
        DbError::StaleStatement(StaleReason::ContextChanged) => plain(3001),
        DbError::StaleStatement(_) => plain(600),
        DbError::WrongEngine(_) => plain(600),
    }
}

#[allow(dead_code)]
const _UNITS: [LengthUnit; 2] = [LengthUnit::Characters, LengthUnit::Bytes];

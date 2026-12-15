//! Vendor error-code mappings for protocol adapters.
//!
//! These functions live at the adapter boundary: the semantic [`DbError`]
//! type deliberately carries no vendor methods, and adapters must never parse
//! display strings to choose a code. Both mappings are exhaustive over the
//! error enum — adding a variant fails compilation here until a conscious
//! code choice is made.

use crate::DbError;

/// Oracle ORA-xxxxx error code for a structured error.
pub fn oracle(error: &DbError) -> u32 {
    match error {
        DbError::Syntax(_) => 900,
        DbError::TableNotFound(_) => 942,
        DbError::InvalidObject(_) => 4063,
        DbError::TableAlreadyExists(_) => 955,
        DbError::ColumnNotFound(_) => 904,
        DbError::UniqueViolation(_) => 1,
        DbError::NotNullViolation(_) => 1400,
        DbError::TypeMismatch(_) => 932,
        DbError::SerializationConflict => 8177,
        DbError::ResourceBusy(_) => 54,
        DbError::DeadlockDetected => 60,
        // Oracle 23ai reports an expired WAIT as ORA-00054, like NOWAIT (the
        // older ORA-30006 is gone).
        DbError::LockWaitTimeout => 54,
        DbError::Partition(_) => 14400,
        DbError::Storage(_) => 600,
        DbError::AuthenticationFailed => 1017,
        DbError::CreateSessionDenied(_) => 1045,
        DbError::InsufficientPrivileges(_) => 1031,
        DbError::UnknownPrincipal(_) => 1918,
        DbError::UnknownSchema(_) => 1435,
        DbError::NameConflict(_) => 1920,
        DbError::NotGranted(_) => 1927,
        DbError::Unsupported(_) => 3001,
        DbError::Constraint(_) => 2290,
        DbError::Internal(_) => 600,
        // ORA-01436: CONNECT BY loop in user data — exact match.
        DbError::ConnectByLoop => 1436,
        // Generic internal-error numbers with safe reconcile-before-retry
        // text; adapters must never expose storage details.
        DbError::CommitOutcomeUnknown { .. } => 600,
        DbError::RecoveryRequired(_) => 600,
        // ORA-01013: user requested cancel of current operation — exact match.
        DbError::Cancelled => 1013,
        // ORA-04030: out of process memory when trying to allocate — the real
        // Oracle code a too-large in-memory operation surfaces as.
        DbError::ResourceExceeded(_) => 4030,
        // Exact Oracle matches for the structured semantic errors.
        DbError::SingleRowSubqueryMultiRow => 1427,
        DbError::SubqueryTooManyColumns { .. } => 913,
        DbError::SetOperationColumnCount { .. } => 1789,
        DbError::SetOperationTypeMismatch { .. } => 1790,
        DbError::DistinctOrderByNotSelected(_) => 1791,
        // ORA-06550: the PL/SQL compilation umbrella code.
        DbError::PlsqlCompile(_) => 6550,
        DbError::Oracle { code, .. } => *code,
        // No Oracle analogue; the generic internal-error number.
        DbError::Mysql { .. } => 600,
    }
}

/// MySQL error number for a structured error. Kept for the future second
/// adapter even though no MySQL listener exists in this program.
pub fn mysql(error: &DbError) -> u16 {
    match error {
        DbError::Syntax(_) => 1064,
        DbError::TableNotFound(_) => 1146,
        DbError::InvalidObject(_) => 1356,
        DbError::TableAlreadyExists(_) => 1050,
        DbError::ColumnNotFound(_) => 1054,
        DbError::UniqueViolation(_) => 1062,
        DbError::NotNullViolation(_) => 1048,
        DbError::TypeMismatch(_) => 1366,
        DbError::SerializationConflict => 1213,
        DbError::ResourceBusy(_) => 1205,
        DbError::DeadlockDetected => 1213,
        DbError::LockWaitTimeout => 1205,
        DbError::Partition(_) => 1526,
        DbError::Storage(_) => 1105,
        DbError::AuthenticationFailed => 1045,
        DbError::CreateSessionDenied(_) => 1045,
        // ER_TABLEACCESS_DENIED_ERROR, ER_CANNOT_USER, ER_NONEXISTING_GRANT.
        DbError::InsufficientPrivileges(_) => 1142,
        DbError::UnknownPrincipal(_) => 1396,
        // ER_BAD_DB_ERROR.
        DbError::UnknownSchema(_) => 1049,
        DbError::NameConflict(_) => 1396,
        DbError::NotGranted(_) => 1141,
        DbError::Unsupported(_) => 1235,
        DbError::Constraint(_) => 3819,
        DbError::Internal(_) => 1105,
        // MySQL has no hierarchical-query execution; unreachable in practice.
        DbError::ConnectByLoop => 1105,
        DbError::CommitOutcomeUnknown { .. } => 1105,
        DbError::RecoveryRequired(_) => 1105,
        // ER_QUERY_INTERRUPTED (1317) for cancellation; ER_OUTOFMEMORY (1031)
        // for operator budgets.
        DbError::Cancelled => 1317,
        DbError::ResourceExceeded(_) => 1031,
        // Oracle conditions the shared engine raises under MySQL semantics
        // carry the MySQL error they correspond to.
        DbError::Oracle { code, .. } => match code {
            // ORA-02291 / ORA-02292: ER_NO_REFERENCED_ROW_2 / ER_ROW_IS_REFERENCED_2.
            2291 => 1452,
            2292 => 1451,
            // ORA-12899: ER_DATA_TOO_LONG (strict mode) — MySQL 1406.
            12899 => 1406,
            // ORA-01438 and the unsigned range check: ER_WARN_DATA_OUT_OF_RANGE.
            1438 => 1264,
            // ORA-01476: ER_DIVISION_BY_ZERO.
            1476 => 1365,
            // ORA-01722: ER_TRUNCATED_WRONG_VALUE_FOR_FIELD family.
            1722 => 1366,
            // ORA-02290: ER_CHECK_CONSTRAINT_VIOLATED.
            2290 => 3819,
            // ORA-01858 and its date siblings: ER_TRUNCATED_WRONG_VALUE.
            1858 | 1861 | 1830 | 1839 | 1843 => 1292,
            _ => 1105,
        },
        DbError::Mysql { code, .. } => *code,
        // ER_SUBQUERY_NO_1_ROW (1242): exact MySQL analogue of ORA-01427.
        DbError::SingleRowSubqueryMultiRow => 1242,
        // ER_OPERAND_COLUMNS (1241): exact analogue of ORA-00913.
        DbError::SubqueryTooManyColumns { .. } => 1241,
        // ER_WRONG_NUMBER_OF_COLUMNS_IN_SELECT (1222): UNION branch count.
        DbError::SetOperationColumnCount { .. } => 1222,
        // MySQL coerces UNION branch types instead of rejecting — no direct
        // analogue; generic unknown error is the honest mapping.
        DbError::SetOperationTypeMismatch { .. } => 1105,
        // MySQL imposes no DISTINCT/ORDER BY selection restriction.
        DbError::DistinctOrderByNotSelected(_) => 1105,
        // MySQL stored-program compile failures surface as 1064 syntax errors.
        DbError::PlsqlCompile(_) => 1064,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_errors() -> Vec<DbError> {
        vec![
            DbError::Syntax("s".into()),
            DbError::TableNotFound("t".into()),
            DbError::InvalidObject("v".into()),
            DbError::TableAlreadyExists("t".into()),
            DbError::ColumnNotFound("c".into()),
            DbError::UniqueViolation("u".into()),
            DbError::NotNullViolation("n".into()),
            DbError::TypeMismatch("t".into()),
            DbError::SerializationConflict,
            DbError::ResourceBusy("row".into()),
            DbError::DeadlockDetected,
            DbError::LockWaitTimeout,
            DbError::Partition("p".into()),
            DbError::Storage("s".into()),
            DbError::CommitOutcomeUnknown {
                batch_id: Some(7),
                detail: "d".into(),
            },
            DbError::RecoveryRequired("r".into()),
            DbError::Cancelled,
            DbError::ResourceExceeded("b".into()),
            DbError::AuthenticationFailed,
            DbError::CreateSessionDenied("u".into()),
            DbError::InsufficientPrivileges("p".into()),
            DbError::UnknownPrincipal("u".into()),
            DbError::UnknownSchema("u".into()),
            DbError::NameConflict("u".into()),
            DbError::NotGranted("u".into()),
            DbError::Unsupported("u".into()),
            DbError::Constraint("c".into()),
            DbError::Internal("i".into()),
        ]
    }

    #[test]
    fn oracle_codes_are_distinct_where_semantics_differ() {
        let errors = sample_errors();
        assert_eq!(oracle(&DbError::TableNotFound("x".into())), 942);
        assert_eq!(oracle(&DbError::UniqueViolation("x".into())), 1);
        assert_eq!(oracle(&DbError::SerializationConflict), 8177);
        assert_eq!(oracle(&DbError::ResourceBusy("x".into())), 54);
        assert_eq!(oracle(&DbError::DeadlockDetected), 60);
        assert_eq!(oracle(&DbError::LockWaitTimeout), 54);
        assert_eq!(oracle(&DbError::AuthenticationFailed), 1017);
        assert_eq!(oracle(&DbError::CreateSessionDenied("bob".into())), 1045);
        // Every variant maps to a nonzero code.
        for error in errors {
            assert!(oracle(&error) > 0);
        }
    }

    #[test]
    fn mysql_codes_cover_every_variant() {
        assert_eq!(mysql(&DbError::TableNotFound("x".into())), 1146);
        assert_eq!(mysql(&DbError::UniqueViolation("x".into())), 1062);
        assert_eq!(mysql(&DbError::SerializationConflict), 1213);
        for error in sample_errors() {
            assert!(mysql(&error) > 0);
        }
    }
}

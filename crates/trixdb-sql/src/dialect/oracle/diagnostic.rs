//! Oracle rendering of engine conditions.
//!
//! A total function from (condition, context, profile) to a [`Diagnostic`].
//! Oracle numbers, wording and the absence of a SQLSTATE live here and only
//! here; nothing in this file reads a MySQL number. Adding a [`DbError`]
//! variant fails compilation of this match until a conscious Oracle choice is
//! made.

use trixdb_core::{
    DatetimeFault, DbError, Diagnostic, Fault, FaultContext, FunctionFault, IdentityFault,
    LengthUnit, NamedWindowFault, ObjectKind, RangeDomain, ReferencedTarget, Rule, SequenceFault,
    StaleReason, TemporalFault, Vendor, WindowFrameFault,
};

/// Version and mode inputs of the Oracle renderer. Empty today; every Oracle
/// number below is the one the current profile reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct OracleProfile;

/// Render a fault for an Oracle client.
pub fn render(fault: &Fault, profile: &OracleProfile) -> Diagnostic {
    diagnose(&fault.condition, &fault.context, profile)
}

/// Render a condition surfaced in `context` for an Oracle client.
pub fn diagnose(error: &DbError, context: &FaultContext, _profile: &OracleProfile) -> Diagnostic {
    // Oracle batch-error offsets are zero-based like the context row, so the
    // row needs no conversion; the TNS protocol reports it separately from the
    // text, not inside it.
    let (code, mut text) = classify(error);
    text.push_str(&trixdb_core::definition_suffix(&text, &context.origin));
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

fn batch_suffix(batch_id: Option<u64>) -> String {
    batch_id.map_or_else(String::new, |id| format!(" (batch {id})"))
}

fn ora(code: u32, message: impl std::fmt::Display) -> (u32, String) {
    (code, format!("ORA-{code:05}: {message}"))
}

fn classify(error: &DbError) -> (u32, String) {
    let plain = |code: u32| (code, error.to_string());
    match error {
        DbError::Syntax(_) => plain(900),
        DbError::TableNotFound(_) => plain(942),
        DbError::DropTargetMissing { kind, .. } => plain(match kind {
            // Oracle has neither events nor the conditions of dynamic SQL by name.
            ObjectKind::Event => 600,
            ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView => 942,
            ObjectKind::Index => 1418,
            ObjectKind::Sequence => 2289,
            ObjectKind::Synonym => 1434,
            ObjectKind::PublicSynonym => 1432,
            ObjectKind::Trigger => 4080,
            ObjectKind::Procedure
            | ObjectKind::Function
            | ObjectKind::Package
            | ObjectKind::PackageBody
            | ObjectKind::Type => 4043,
        }),
        DbError::ReferencedKeyInUse { target, .. } => plain(match target {
            ReferencedTarget::Table => 2449,
            ReferencedTarget::Truncate => 2266,
            ReferencedTarget::Key => 2273,
            ReferencedTarget::Column => 12992,
        }),
        // ORA-02441 names the missing primary key; ORA-02443 a named one.
        DbError::ConstraintMissing { name, .. } => plain(if name.is_none() { 2441 } else { 2443 }),
        DbError::ConstraintNameInUse(_) => plain(2264),
        DbError::PrimaryKeyExists => plain(2260),
        DbError::ColumnHasNulls { .. } => plain(1449),
        DbError::CannotDropAllColumns => plain(12983),
        DbError::ColumnAlreadyExists(_) => plain(957),
        DbError::IndexAlreadyExists(_) => plain(955),
        // Numbers from memory of the Oracle error reference; needs evidence.
        DbError::Sequence { fault, .. } => plain(match fault {
            SequenceFault::ExceedsMax | SequenceFault::CounterOverflow => 8004,
            SequenceFault::BelowMin => 8003,
            SequenceFault::IncrementZero => 4002,
            SequenceFault::MinExceedsMax => 4004,
            SequenceFault::MinAboveCurrent { .. } => 4007,
            SequenceFault::MaxBelowCurrent { .. } => 4009,
            SequenceFault::CacheTooSmall => 4010,
            SequenceFault::StartNotAlterable => 2283,
            SequenceFault::ValueOutOfRange => 4003,
        }),
        DbError::Rule(rule) => plain(match rule {
            Rule::NotPreparable
            | Rule::UnknownPreparedStatement { .. }
            | Rule::RecursiveFunction
            | Rule::WrongVariableValue { .. }
            | Rule::ExecuteArguments => 600,
            Rule::CheckSubquery => 2251,
            Rule::CheckSystemVariable => 2436,
            Rule::CheckOtherColumn => 2438,
            Rule::ForeignKeyAction => 905,
            Rule::ForeignKeyParentWithoutKey => 2268,
            Rule::ForeignKeyColumnCount => 2256,
            Rule::ForeignKeyNoMatchingKey => 2270,
            Rule::ForeignKeyTypeMismatch => 2267,
            Rule::VirtualColumnWrite(trixdb_core::WriteKind::Update) => 54017,
            Rule::VirtualColumnWrite(trixdb_core::WriteKind::Insert) => 54013,
            Rule::IdentityAlwaysWrite(trixdb_core::WriteKind::Update) => 32796,
            Rule::IdentityAlwaysWrite(trixdb_core::WriteKind::Insert) => 32795,
            Rule::MergeUpdatesJoinColumn(_) => 38104,
            Rule::MergeUnstableRows => 30926,
            Rule::HierarchyFunctionWithoutConnectBy => 30002,
            Rule::SiblingsWithoutConnectBy => 976,
            Rule::DuplicateWithName => 32031,
            Rule::ViewColumnNeedsAlias => 998,
            Rule::MandatoryColumnNeedsEmptyTable => 1758,
            Rule::ColumnInMultiColumnConstraint => 12991,
            Rule::ModifyTypeNeedsEmptyColumn => 1439,
            Rule::ConstraintNullValues => 2296,
            Rule::RenameAcrossSchemas => 14047,
            Rule::DropUserNeedsCascade(_) => 1922,
            Rule::UnusedPrimaryKeyColumn => 12988,
            Rule::RecursiveCycle | Rule::RecursionTooDeep(_) => 32044,
            Rule::RecursiveWithoutUnionAll => 32040,
            Rule::RecursiveWithoutAnchor => 32040,
            Rule::RecursiveColumnCount => 1789,
            Rule::SysConnectByPathArguments => 909,
            Rule::SysConnectByPathSeparator => 30003,
            Rule::SelectNotGrouped | Rule::HavingNotGrouped => 979,
            Rule::SelectNotSingleGroup => 937,
            Rule::LockTableUnknown(_)
            | Rule::LockTableRepeated(_)
            | Rule::TableNotLocked(_)
            | Rule::TableReadLocked(_) => 904,
            Rule::LockingRead { in_view: false } => 1786,
            Rule::LockingRead { in_view: true } => 2014,
            Rule::AliasColumnCount => 32038,
            Rule::AmbiguousColumn(_) => 918,
            Rule::JoinColumnQualifier { natural: true } => 25155,
            Rule::JoinColumnQualifier { natural: false } => 25154,
            Rule::FunctionArgumentCount(_) => 909,
            Rule::PercentileFraction(_) => 30493,
            Rule::WindowNotAllowed(_) => 30483,
            Rule::WindowOrderNotAllowed => 30487,
            Rule::WindowFrame(fault) => match fault {
                WindowFrameFault::Unordered => 30485,
                WindowFrameFault::OrderKeyType => 902,
                WindowFrameFault::Offset => 1428,
                WindowFrameFault::LoneFollowing => 2000,
                WindowFrameFault::OrderKeys
                | WindowFrameFault::Reversed
                | WindowFrameFault::StartsAtEnd
                | WindowFrameFault::EndsAtStart => 30486,
            },
            Rule::WindowRequiresOrder(_) => 30485,
            Rule::NamedWindow(fault, _) => match fault {
                NamedWindowFault::Duplicate => 32782,
                NamedWindowFault::Partitioned => 32783,
                NamedWindowFault::Undefined | NamedWindowFault::Circular => 32784,
                NamedWindowFault::Ordered => 32786,
                NamedWindowFault::Framed => 30485,
            },
            Rule::CurrvalBeforeNextval { .. } => 8002,
            Rule::PivotAggregate => 56902,
            Rule::RecursionDepth(_) => 36,
            Rule::ImpureExpression => 54002,
            Rule::ZonedKey => 2329,
            Rule::TransactionControlInTrigger(_) => 4092,
            Rule::SetTransactionNotFirst => 1453,
            Rule::StatisticsUnavailable { .. } => 20000,
            Rule::IndexEnforcesKey(_) => 2429,
            Rule::MutatingTable(_) => 4091,
            Rule::EnableCheckViolation => 2293,
            Rule::EnableUniqueViolation => 2437,
            Rule::EnableForeignKeyViolation => 2298,
            // Numbers below need reference evidence.
            Rule::DefaultWithGenerated => 900,
            Rule::PrimaryKeyColumnNull(_) => 1451,
            Rule::SpatialIndexKeyParts
            | Rule::SpatialIndexPrefix
            | Rule::SpatialIndexGeometry
            | Rule::SpatialIndexNotNull
            | Rule::ColumnHasNoDefault(_)
            | Rule::FulltextIndexMissing
            | Rule::DefinerMissing { .. }
            | Rule::NoTablesUsed
            | Rule::UnknownInformationSchemaTable(_)
            | Rule::MultiTableUpdateClause(_)
            | Rule::DerivedTableWithoutAlias
            | Rule::BuiltinNameApart(_)
            | Rule::DuplicateTableAlias(_) => 900,
            Rule::ViewCheckOptionFailed(_) => 1402,
            Rule::AggregateInOrderBy(_) => 934,
            Rule::RenameTargetExists(_) => 955,
            Rule::ViewNotInsertable(_) | Rule::ViewNotUpdatable { .. } => 1732,
            Rule::ConstraintNotDeferrable => 2447,
        }),
        DbError::SavepointMissing(_) => plain(1086),
        DbError::SessionPoisoned => plain(600),
        DbError::ProgramUnitNotFound(_) => plain(4042),
        // Authentication-time refusals are ORA-01017; a principal that
        // vanished under an open session keeps the privilege number.
        DbError::Identity(IdentityFault::PrincipalGone { .. }) => plain(1031),
        DbError::Identity(_) => plain(1017),
        DbError::DmlInQuery => plain(14551),
        DbError::ReadOnlyTransaction => plain(1456),
        DbError::UnknownTimeZone(_) => plain(1882),
        // The statement never ran; the session is unusable.
        DbError::SessionInvalidated { batch_id, .. } => ora(
            600,
            format!(
                "session is invalid after a commit of unknown outcome{}; statement not run; reopen the session and reconcile",
                batch_suffix(*batch_id)
            ),
        ),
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
        DbError::PartitionMoveDisabled => ora(
            14402,
            "updating partition key column would cause a partition change",
        ),
        DbError::Partition(_) => plain(14400),
        // Storage details never reach the client; the condition keeps them.
        DbError::Storage(_) => ora(600, "internal error code"),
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
        DbError::Internal(_) => ora(600, "internal error code"),
        DbError::ConnectByLoop => plain(1436),
        // Generic internal-error numbers with reconcile-before-retry text;
        // storage details never reach the client.
        DbError::CommitOutcomeUnknown { batch_id, .. } => ora(
            600,
            format!(
                "commit outcome unknown{}; reconcile before retry",
                batch_suffix(*batch_id)
            ),
        ),
        DbError::RecoveryRequired(_) => ora(
            600,
            "recovery required: close and reopen the database before continuing",
        ),
        DbError::Cancelled => plain(1013),
        DbError::ResourceExceeded(_) => plain(4030),
        DbError::OutputBufferOverflow { limit } => (
            20000,
            format!("ORA-20000: ORU-10027: buffer overflow, limit of {limit} bytes"),
        ),
        DbError::SingleRowSubqueryMultiRow => plain(1427),
        DbError::SubqueryTooManyColumns { .. } => plain(913),
        DbError::SetOperationColumnCount { .. } => plain(1789),
        DbError::SetOperationTypeMismatch { .. } => plain(1790),
        DbError::DistinctOrderByNotSelected(_) => plain(1791),
        DbError::PlsqlCompile(_) => plain(6550),

        // Frontend-owned raw errors.
        DbError::Oracle { code, .. } => plain(*code),
        // A MySQL-language error has no Oracle number; never guess one.
        DbError::Mysql { .. } | DbError::Raised(_) => {
            (600, format!("error raised by the MySQL dialect: {error}"))
        }
        DbError::DatabaseExists(_) | DbError::DatabaseMissing(_) => plain(600),
        DbError::UnknownSystemVariable(name) => (
            600,
            format!(
                "error raised by the MySQL dialect: Unknown system variable '{}'",
                name.to_ascii_lowercase()
            ),
        ),
        DbError::Variable(fault) => (600, format!("error raised by the MySQL dialect: {fault}")),
        DbError::Evaluator(fault) if fault.vendor == Vendor::Mysql => (
            600,
            format!("error raised by the MySQL dialect: {}", fault.message),
        ),
        DbError::Evaluator(fault) => (600, fault.message.clone()),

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
            RangeDomain::Unsigned => ora(1438, "value out of range for unsigned column"),
            // A declared integer domain created by another frontend has no
            // Oracle type of its own; the NUMBER precision error is the closest
            // vendor condition. Needs reference evidence.
            RangeDomain::DeclaredType { .. } => ora(1438, error),
            RangeDomain::IntervalLeading { .. } => ora(1873, error),
        },
        DbError::NumericOverflow { operation } => {
            ora(1426, format!("numeric overflow: {operation}"))
        }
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
        DbError::WindowArgument { requested, .. } => {
            ora(1428, format!("argument {requested} is out of range"))
        }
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
        DbError::Function(fault) => ora(function_code(fault), fault),
    }
}

/// The number Oracle gives each built-in function failure.
fn function_code(fault: &FunctionFault) -> u32 {
    match fault {
        FunctionFault::Datetime(fault) => match fault {
            DatetimeFault::Year => 1841,
            DatetimeFault::Month => 1843,
            DatetimeFault::Day => 1847,
            DatetimeFault::DayOfMonth => 1839,
            DatetimeFault::DayOfYear => 1848,
            DatetimeFault::Julian => 1854,
            DatetimeFault::DayOfWeek => 1846,
            DatetimeFault::WeekdayConflict => 1835,
            DatetimeFault::Hour12 => 1849,
            DatetimeFault::Hour24 => 1850,
            DatetimeFault::Minute => 1851,
            DatetimeFault::Second => 1852,
            DatetimeFault::SecondOfDay => 1853,
            DatetimeFault::Meridian => 1855,
            DatetimeFault::Era => 1856,
            DatetimeFault::MeridianWithHour24 => 1818,
            DatetimeFault::EraWithSignedYear => 1819,
            DatetimeFault::ElementTwice => 1810,
            DatetimeFault::YearTwice => 1812,
            DatetimeFault::HourTwice => 1813,
            DatetimeFault::MonthTwice => 1816,
            DatetimeFault::OutputOnly => 1820,
            DatetimeFault::Model => 1821,
            DatetimeFault::TextLeft => 1830,
            DatetimeFault::TooShort => 1840,
            DatetimeFault::NonNumeric => 1858,
            DatetimeFault::Literal => 1861,
            DatetimeFault::NumericLength => 1862,
            DatetimeFault::Interval => 1867,
            DatetimeFault::ZoneHour => 1874,
            DatetimeFault::ZoneMinute => 1875,
            DatetimeFault::NewTimeZone => 1857,
            DatetimeFault::ExtractField => 30076,
        },
        FunctionFault::ArgumentValue(_) => 1428,
        FunctionFault::RegexBracket => 12726,
        FunctionFault::RegexReference => 12727,
        FunctionFault::RegexRange => 12728,
        FunctionFault::RegexClass => 12729,
        FunctionFault::RegexCollation => 12731,
        FunctionFault::RegexInterval => 12732,
        FunctionFault::RegexTooLong => 12733,
        FunctionFault::UnicodeEscape => 30186,
        FunctionFault::HashMethod => 3052,
        FunctionFault::NlsParameter => 12702,
        FunctionFault::BucketCount => 30494,
        FunctionFault::IllegalArgument => 1760,
        FunctionFault::NotDayOfWeek => 1846,
        FunctionFault::YearOutOfRange => 1841,
        FunctionFault::InvalidHex => 1465,
        FunctionFault::UnsupportedRegex => 12725,
        FunctionFault::ArgumentOutOfRange => 1428,
        FunctionFault::PrecisionSpecifier => 1898,
        FunctionFault::DateFormat => 1821,
        FunctionFault::NumberFormat => 1481,
        FunctionFault::InvalidRowId => 1410,
        FunctionFault::NotDatetime(_) => 30084,
        FunctionFault::UnknownRegion => 1882,
        FunctionFault::JsonPath(_) => 40442,
        FunctionFault::JsonSyntax => 40441,
        FunctionFault::JsonNoValue(_) => 40462,
        FunctionFault::JsonNonScalar(_) => 40456,
        FunctionFault::JsonMultipleValues(_) => 40470,
        FunctionFault::JsonWrapperRequired => 40480,
        FunctionFault::JsonDefaultNotConstant => 40455,
    }
}

#[allow(dead_code)]
const _UNITS: [LengthUnit; 2] = [LengthUnit::Characters, LengthUnit::Bytes];

#[cfg(test)]
mod function_fault_tests {
    use super::*;

    #[test]
    fn value_function_failures_keep_their_oracle_numbers() {
        for (fault, text) in [
            (FunctionFault::InvalidRowId, "ORA-01410: invalid ROWID"),
            (FunctionFault::JsonSyntax, "ORA-40441: JSON syntax error"),
            (
                FunctionFault::NumberFormat,
                "ORA-01481: invalid number format model",
            ),
        ] {
            assert_eq!(sqlerrm(&DbError::Function(fault)), text);
        }
    }
}

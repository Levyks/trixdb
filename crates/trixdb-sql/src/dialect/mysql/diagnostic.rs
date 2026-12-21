//! MySQL rendering of engine conditions.
//!
//! A total function from (condition, context, profile) to a [`Diagnostic`].
//! MySQL numbers, SQLSTATE values and wording live here and only here;
//! nothing in this file reads an Oracle number. A raw Oracle-language error
//! crossing to a MySQL client becomes a defined generic error (1105) that
//! carries the nested cause text, never a guessed number.

use trixdb_core::{
    DbError, Diagnostic, Fault, FaultContext, ForeignKeyRef, IdentityFault, NamedWindowFault,
    ObjectKind, RangeDomain, ReferencedTarget, Rule, StaleReason, Vendor, WindowFrameFault,
};

/// Mode inputs of the MySQL renderer. Empty today: strict-versus-warning
/// decisions are made during binding and execution, not while rendering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct MysqlProfile;

/// Render a fault for a MySQL client.
pub fn render(fault: &Fault, profile: &MysqlProfile) -> Diagnostic {
    diagnose(&fault.condition, &fault.context, profile)
}

/// Render a condition surfaced in `context` for a MySQL client.
pub fn diagnose(error: &DbError, context: &FaultContext, _profile: &MysqlProfile) -> Diagnostic {
    // MySQL numbers rows from one in message text; the context is zero-based.
    let row = context.row.map_or(1, |row| row.saturating_add(1));
    if let DbError::Raised(raised) = error {
        return Diagnostic {
            vendor: Vendor::Mysql,
            code: raised.code,
            state: Some(raised.state.clone().into()),
            text: raised.message.clone(),
        };
    }
    let (code, mut text) = classify(error, row);
    text.push_str(&trixdb_core::definition_suffix(&text, &context.origin));
    Diagnostic {
        vendor: Vendor::Mysql,
        code: u32::from(code),
        state: Some(sqlstate(code).into()),
        text,
    }
}

/// The MySQL number of a condition surfaced at the first row.
pub fn code(error: &DbError) -> u16 {
    classify(error, 1).0
}

/// Every MySQL number this renderer (and the MySQL-language constructors in
/// `raise.rs`) can emit. A server maps each to its wire representation; a test
/// keeps this list and the renderer in step.
pub const EMITTED_CODES: &[u16] = &[
    1007, 1008, 1010, 1037, 1045, 1048, 1049, 1050, 1051, 1052, 1054, 1055, 1060, 1061, 1062, 1064,
    1068, 1070, 1089, 1090, 1091, 1099, 1100, 1105, 1110, 1136, 1138, 1171, 1422, 1141, 1142, 1146,
    1191, 1193, 1205, 1213, 1222, 1235, 1241, 1242, 1252, 1264, 1292, 1298, 1305, 1317, 1356, 1360,
    1365, 1366, 1396, 1397, 1399, 1406, 1451, 1452, 1526, 1553, 1582, 1615, 1687, 1690, 1701, 1792,
    1829, 3105, 3730, 3819,
];

pub use crate::dialect::mysql::sqlstate::sqlstate;

fn quote(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn quote_list(names: &[String]) -> String {
    names
        .iter()
        .map(|n| quote(n))
        .collect::<Vec<_>>()
        .join(", ")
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

fn batch_suffix(batch_id: Option<u64>) -> String {
    batch_id.map_or_else(String::new, |id| format!(" (batch {id})"))
}

fn generic(cause: String) -> (u16, String) {
    (1105, cause)
}

fn classify(error: &DbError, row: u64) -> (u16, String) {
    let plain = |code: u16| (code, error.to_string());
    match error {
        DbError::Syntax(_) => plain(1064),
        // ER_NO_SUCH_TABLE.
        DbError::TableNotFound(name) => (1146, format!("Table '{}' doesn't exist", name.to_lowercase())),
        DbError::DropTargetMissing { kind, name } => match kind {
            // ER_BAD_TABLE_ERROR: DROP TABLE and DROP VIEW alike.
            ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView => {
                (1051, format!("Unknown table '{}'", name.to_lowercase()))
            }
            // ER_CANT_DROP_FIELD_OR_KEY.
            ObjectKind::Index => (
                1091,
                format!("Can't DROP '{name}'; check that column/key exists"),
            ),
            // ER_TRG_DOES_NOT_EXIST.
            ObjectKind::Trigger => (1360, "Trigger does not exist".to_string()),
            // ER_SP_DOES_NOT_EXIST.
            ObjectKind::Procedure => (1305, format!("PROCEDURE {name} does not exist")),
            ObjectKind::Function => (1305, format!("FUNCTION {name} does not exist")),
            // Sequences, synonyms and packages do not exist in MySQL.
            _ => generic(error.to_string()),
        },
        DbError::ReferencedKeyInUse {
            target,
            name,
            referencing,
        } => match target {
            // ER_FK_CANNOT_DROP_PARENT.
            ReferencedTarget::Table => (
                3730,
                match referencing {
                    Some(child) => format!(
                        "Cannot drop table '{name}' referenced by a foreign key constraint on table '{child}'"
                    ),
                    None => format!(
                        "Cannot drop table '{name}' referenced by a foreign key constraint"
                    ),
                },
            ),
            // ER_TRUNCATE_ILLEGAL_FK.
            ReferencedTarget::Truncate => (
                1701,
                "Cannot truncate a table referenced in a foreign key constraint".to_string(),
            ),
            // ER_DROP_INDEX_FK.
            ReferencedTarget::Key => (
                1553,
                format!("Cannot drop index '{name}': needed in a foreign key constraint"),
            ),
            // ER_FK_COLUMN_CANNOT_DROP_CHILD; the constraint name is not carried.
            ReferencedTarget::Column => (
                1829,
                match referencing {
                    Some(child) => format!(
                        "Cannot drop column '{name}': needed in a foreign key constraint of table '{child}'"
                    ),
                    None => format!("Cannot drop column '{name}': needed in a foreign key constraint"),
                },
            ),
        },
        // ER_CANT_DROP_FIELD_OR_KEY covers a missing primary key; a named
        // constraint has a different number per constraint kind, which the
        // condition does not carry. Needs reference evidence.
        DbError::ConstraintMissing { name: None, action: trixdb_core::ConstraintAction::Drop } => (
            1091,
            "Can't DROP 'PRIMARY'; check that column/key exists".to_string(),
        ),
        // ER_CONSTRAINT_NOT_FOUND.
        DbError::ConstraintMissing { name: Some(name), .. } => (
            3940,
            format!("Constraint '{}' does not exist.", name.to_lowercase()),
        ),
        DbError::ConstraintMissing { .. } => generic(error.to_string()),
        // MySQL has per-kind duplicate-name numbers (1061, 1826, 3822); the
        // condition does not carry the kind. Needs reference evidence.
        DbError::ConstraintNameInUse(_) => generic(error.to_string()),
        // ER_MULTIPLE_PRI_KEY.
        DbError::PrimaryKeyExists => (1068, "Multiple primary key defined".to_string()),
        // ER_INVALID_USE_OF_NULL.
        DbError::ColumnHasNulls { .. } => (1138, "Invalid use of NULL value".to_string()),
        // ER_CANT_REMOVE_ALL_FIELDS.
        DbError::CannotDropAllColumns => (
            1090,
            "You can't delete all columns with ALTER TABLE; use DROP TABLE instead".to_string(),
        ),
        // ER_DUP_FIELDNAME.
        DbError::ColumnAlreadyExists(name) => (1060, format!("Duplicate column name '{name}'")),
        // ER_DUP_KEYNAME.
        DbError::IndexAlreadyExists(name) => (1061, format!("Duplicate key name '{name}'")),
        // MySQL has no sequences.
        DbError::Sequence { .. } => generic(error.to_string()),
        // No established MySQL number for a function that changes data inside
        // a query; needs reference evidence.
        DbError::DmlInQuery => generic(error.to_string()),
        DbError::Rule(rule) => match rule {
            // ER_INVALID_USE_OF_NULL.
            Rule::ConstraintNullValues => (1138, "Invalid use of NULL value".to_string()),
            // ER_CANT_CHANGE_TX_CHARACTERISTICS.
            Rule::SetTransactionNotFirst => (
                1568,
                "Transaction characteristics can't be changed while a transaction is in progress"
                    .to_string(),
            ),
            // ER_UNSUPPORTED_PS.
            Rule::NotPreparable => (
                1295,
                "This command is not supported in the prepared statement protocol yet".to_string(),
            ),
            // ER_UNKNOWN_STMT_HANDLER.
            Rule::UnknownPreparedStatement { name, verb } => (
                1243,
                format!("Unknown prepared statement handler ({name}) given to {verb}"),
            ),
            // ER_WRONG_VALUE_FOR_VAR.
            Rule::WrongVariableValue { name, value } => (
                1231,
                format!("Variable '{name}' can't be set to the value of '{value}'"),
            ),
            // ER_SP_NO_RECURSION.
            Rule::RecursiveFunction => (
                1424,
                "Recursive stored functions and triggers are not allowed.".to_string(),
            ),
            // ER_WRONG_ARGUMENTS.
            Rule::ExecuteArguments => (1210, "Incorrect arguments to EXECUTE".to_string()),
            // ER_CANT_UPDATE_USED_TABLE_IN_SF_OR_TRG.
            Rule::MutatingTable(table) => (
                1442,
                format!(
                    "Can't update table '{}' in stored function/trigger because it is already used by statement which invoked this stored function/trigger.",
                    table.rsplit('.').next().unwrap_or(table).to_lowercase()
                ),
            ),
            // ER_NON_DEFAULT_VALUE_FOR_GENERATED_COLUMN.
            Rule::VirtualColumnWrite(_) => (
                3105,
                "The value specified for a generated column is not allowed".to_string(),
            ),
            // ER_NON_UNIQ_ERROR.
            Rule::AmbiguousColumn(name) => {
                (1052, format!("Column '{name}' in field list is ambiguous"))
            }
            // ER_WRONG_PARAMCOUNT_TO_NATIVE_FCT.
            Rule::FunctionArgumentCount(name) => (
                1582,
                format!("Incorrect parameter count in the call to native function '{name}'"),
            ),
            // ER_WINDOW_INVALID_WINDOW_FUNC_USE.
            Rule::WindowNotAllowed(name) => (
                3593,
                format!(
                    "You cannot use the window function '{}' in this context.'",
                    name.to_lowercase()
                ),
            ),
            Rule::WindowFrame(fault) => {
                let window = "Window '<unnamed window>'";
                match fault {
                    WindowFrameFault::Unordered
                    | WindowFrameFault::OrderKeys
                    | WindowFrameFault::OrderKeyType => (
                        3587,
                        format!(
                            "{window} with RANGE N PRECEDING/FOLLOWING frame requires exactly one ORDER BY expression, of numeric or temporal type"
                        ),
                    ),
                    WindowFrameFault::Reversed => (
                        3586,
                        format!(
                            "{window}: frame start or end is negative, NULL or of non-integral type"
                        ),
                    ),
                    WindowFrameFault::StartsAtEnd => (
                        3584,
                        format!("{window}: frame start cannot be UNBOUNDED FOLLOWING."),
                    ),
                    WindowFrameFault::EndsAtStart => (
                        3585,
                        format!("{window}: frame end cannot be UNBOUNDED PRECEDING."),
                    ),
                    // The grammar takes neither form.
                    WindowFrameFault::Offset | WindowFrameFault::LoneFollowing => {
                        (1064, rule.to_string())
                    }
                }
            }
            Rule::NamedWindow(fault, name) => match fault {
                NamedWindowFault::Undefined => {
                    (3579, format!("Window name '{name}' is not defined."))
                }
                NamedWindowFault::Circular => (
                    3580,
                    "There is a circularity in the window dependency graph.".to_string(),
                ),
                NamedWindowFault::Partitioned => (
                    3581,
                    "A window which depends on another cannot define partitioning.".to_string(),
                ),
                NamedWindowFault::Framed => (
                    3582,
                    format!(
                        "Window '{name}' has a frame definition, so cannot be referenced by another window."
                    ),
                ),
                NamedWindowFault::Ordered => (
                    3583,
                    format!(
                        "Window '<unnamed window>' cannot inherit '{name}' since both contain an ORDER BY clause."
                    ),
                ),
                NamedWindowFault::Duplicate => (3591, format!("Window '{name}' is defined twice.")),
            },
            // ER_CTE_MAX_RECURSION_DEPTH.
            Rule::RecursionTooDeep(depth) => (
                3636,
                format!(
                    "Recursive query aborted after {depth} iterations. Try increasing @@cte_max_recursion_depth to a larger value."
                ),
            ),
            // ER_UNRESOLVED_TABLE_LOCK, ER_DUPLICATE_TABLE_LOCK.
            Rule::LockTableUnknown(name) => (
                3568,
                format!("Unresolved table name `{name}` in locking clause."),
            ),
            Rule::LockTableRepeated(name) => (
                3569,
                format!("Table `{name}` appears in multiple locking clauses."),
            ),
            // ER_TABLE_NOT_LOCKED / ER_TABLE_NOT_LOCKED_FOR_WRITE.
            Rule::TableNotLocked(name) => (
                1100,
                format!(
                    "Table '{}' was not locked with LOCK TABLES",
                    name.to_lowercase()
                ),
            ),
            Rule::TableReadLocked(name) => (
                1099,
                format!(
                    "Table '{}' was locked with a READ lock and can't be updated",
                    name.to_lowercase()
                ),
            ),
            // ER_WRONG_FIELD_WITH_GROUP.
            Rule::SelectNotGrouped | Rule::SelectNotSingleGroup => (
                1055,
                "SELECT list is not in GROUP BY clause and contains nonaggregated column; this is incompatible with sql_mode=only_full_group_by".to_string(),
            ),
            // ER_COMMIT_NOT_ALLOWED_IN_SF_OR_TRG.
            Rule::TransactionControlInTrigger(what) if matches!(what.as_str(), "COMMIT" | "ROLLBACK") => (
                1422,
                "Explicit or implicit commit is not allowed in stored function or trigger.".to_string(),
            ),
            // ER_PRIMARY_CANT_HAVE_NULL.
            Rule::PrimaryKeyColumnNull(_) => (
                1171,
                "All parts of a PRIMARY KEY must be NOT NULL; if you need NULL in a key, use UNIQUE instead".to_string(),
            ),
            // ER_NONUNIQ_TABLE.
            Rule::DuplicateWithName => (1066, "Not unique table/alias".to_string()),
            // ER_TOO_MANY_KEY_PARTS.
            Rule::SpatialIndexKeyParts => (
                1070,
                "Too many key parts specified; max 1 parts allowed".to_string(),
            ),
            // ER_WRONG_SUB_KEY.
            Rule::SpatialIndexPrefix => (1089, rule.to_string()),
            // ER_GIS_INVALID_DATA is 3037; these two are index-definition errors.
            Rule::SpatialIndexGeometry => (1687, rule.to_string()),
            Rule::SpatialIndexNotNull => (1252, rule.to_string()),
            // ER_CHECK_OPTION_FAILED.
            Rule::ViewCheckOptionFailed(view) => {
                (1369, format!("CHECK OPTION failed '{view}'"))
            }
            // ER_NO_DEFAULT_FOR_FIELD.
            Rule::ColumnHasNoDefault(column) => (
                1364,
                format!("Field '{column}' doesn't have a default value"),
            ),
            // ER_FT_MATCHING_KEY_NOT_FOUND.
            Rule::FulltextIndexMissing => (
                1191,
                "Can't find FULLTEXT index matching the column list".to_string(),
            ),
            // ER_NO_SUCH_USER.
            Rule::DefinerMissing { user, host } => (
                1449,
                format!("The user specified as a definer ('{user}'@'{host}') does not exist"),
            ),
            // ER_AGGREGATE_ORDER_FOR_UNION.
            Rule::AggregateInOrderBy(position) => (
                3029,
                format!(
                    "Expression #{position} of ORDER BY contains aggregate function and applies to the result of a non-aggregated query"
                ),
            ),
            // ER_NO_TABLES_USED.
            Rule::NoTablesUsed => (1096, "No tables used".to_string()),
            // ER_UNKNOWN_TABLE.
            Rule::UnknownInformationSchemaTable(name) => (
                1109,
                format!("Unknown table '{}' in information_schema", name.to_lowercase()),
            ),
            // ER_WRONG_USAGE.
            Rule::MultiTableUpdateClause(clause) => (
                1221,
                format!("Incorrect usage of UPDATE and {clause}"),
            ),
            // ER_DERIVED_MUST_HAVE_ALIAS.
            Rule::DerivedTableWithoutAlias => {
                (1248, "Every derived table must have its own alias".into())
            }
            // ER_FUNC_INEXISTENT_NAME_COLLISION.
            Rule::BuiltinNameApart(name) => (
                1630,
                format!(
                    "FUNCTION {name} does not exist. Check the 'Function Name Parsing and \
                     Resolution' section in the Reference Manual"
                ),
            ),
            // ER_NONUNIQ_TABLE.
            Rule::DuplicateTableAlias(name) => {
                (1066, format!("Not unique table/alias: '{}'", name))
            }
            // ER_TABLE_EXISTS_ERROR.
            Rule::RenameTargetExists(target) => {
                (1050, format!("Table '{target}' already exists"))
            }
            // ER_NON_INSERTABLE_TABLE.
            Rule::ViewNotInsertable(target) => (
                1471,
                format!("The target table '{}' of the INSERT is not insertable-into", target),
            ),
            // ER_VIEW_NONUPD_CHECK.
            Rule::ViewNotUpdatable { action, target } => (
                1288,
                format!(
                    "The target table '{}' of the {} is not updatable",
                    target, action
                ),
            ),
            // MySQL has no deferrable constraint runtime; the parser rule only
            // reaches this dialect through shared metadata.
            Rule::ConstraintNotDeferrable => (1064, rule.to_string()),
            // Every other rule is Oracle-only or has no MySQL number
            // established; needs reference evidence.
            _ => generic(error.to_string()),
        },
        // ER_SP_DOES_NOT_EXIST.
        DbError::Identity(IdentityFault::PrincipalGone { .. }) => plain(1142),
        // ER_ACCESS_DENIED_ERROR.
        DbError::Identity(_) => plain(1045),
        DbError::SessionPoisoned => generic(error.to_string()),
        DbError::ProgramUnitNotFound(name) => (1305, format!("PROCEDURE {name} does not exist")),
        DbError::SavepointMissing(name) => (1305, format!("SAVEPOINT {name} does not exist")),
        // ER_CANT_EXECUTE_IN_READ_ONLY_TRANSACTION.
        DbError::ReadOnlyTransaction => (
            1792,
            "Cannot execute statement in a READ ONLY transaction.".to_string(),
        ),
        // ER_UNKNOWN_TIME_ZONE.
        DbError::UnknownTimeZone(name) => (1298, format!("Unknown or incorrect time zone: '{name}'")),
        DbError::SessionInvalidated { batch_id, .. } => generic(format!(
            "Session is invalid after a commit of unknown outcome{}; statement not run; reopen the session and reconcile",
            batch_suffix(*batch_id)
        )),
        DbError::InvalidObject(_) => plain(1356),
        DbError::TableAlreadyExists(_) => plain(1050),
        DbError::ColumnNotFound(_) => plain(1054),
        DbError::UniqueViolation(key) => match (&key.table, key.values.is_empty()) {
            (Some(table), false) => {
                let index = key.index.as_deref().unwrap_or("PRIMARY");
                let index = if index.eq_ignore_ascii_case("PRIMARY") {
                    "PRIMARY".to_string()
                } else {
                    index.to_lowercase()
                };
                (
                    1062,
                    format!(
                        "Duplicate entry '{}' for key '{}.{}'",
                        key.values.join("-"),
                        table.to_lowercase(),
                        index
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
        // ER_LOCK_NOWAIT.
        DbError::ResourceBusy(_) => (
            3572,
            "Statement aborted because lock(s) could not be acquired immediately and NOWAIT is set."
                .to_string(),
        ),
        DbError::DeadlockDetected => plain(1213),
        DbError::LockWaitTimeout => plain(1205),
        DbError::Partition(_) => plain(1526),
        DbError::PartitionMoveDisabled => plain(1105),
        // Private detail never reaches the client; the condition keeps it.
        DbError::Storage(_) => generic("Internal error".to_string()),
        DbError::AuthenticationFailed => plain(1045),
        DbError::CreateSessionDenied(_) => plain(1045),
        DbError::InsufficientPrivileges(_) => plain(1142),
        DbError::UnknownPrincipal(_) => plain(1396),
        DbError::UnknownSchema(schema) => (
            1049,
            format!("Unknown database '{}'", schema.to_lowercase()),
        ),
        DbError::NameConflict(_) => plain(1396),
        DbError::NotGranted(_) => plain(1141),
        DbError::DatabaseExists(schema) => (
            1007,
            format!(
                "Can't create database '{}'; database exists",
                schema.to_lowercase()
            ),
        ),
        DbError::DatabaseMissing(schema) => (
            1008,
            format!(
                "Can't drop database '{}'; database doesn't exist",
                schema.to_lowercase()
            ),
        ),
        DbError::UnknownSystemVariable(name) => (
            1193,
            format!("Unknown system variable '{}'", name.to_ascii_lowercase()),
        ),
        DbError::Variable(fault) => {
            use trixdb_core::VariableFault as F;
            match fault {
                F::WrongValue { .. } => (1231, fault.to_string()),
                F::WrongType { .. } => (1232, fault.to_string()),
                F::ReadOnly { .. } | F::WrongScope { .. } => (1238, fault.to_string()),
                F::GlobalVariable { .. } => (1229, fault.to_string()),
                F::SessionVariable { .. } => (1228, fault.to_string()),
                F::GlobalOnly { .. } => (1621, fault.to_string()),
                F::CollationCharset { .. } => (1253, fault.to_string()),
                F::UnknownLocale { .. } => (1649, fault.to_string()),
                F::UnknownCharset { .. } => (1115, fault.to_string()),
                F::UnknownCollation { .. } => (1273, fault.to_string()),
            }
        }
        DbError::Evaluator(fault) if fault.vendor == Vendor::Mysql => {
            (fault.code, fault.message.clone())
        }
        DbError::Evaluator(fault) => generic(fault.message.clone()),
        DbError::Unsupported(_) => plain(1235),
        DbError::Internal(_) => generic("Internal error".to_string()),
        // MySQL has no hierarchical-query execution.
        DbError::ConnectByLoop => plain(1105),
        DbError::CommitOutcomeUnknown { batch_id, .. } => generic(format!(
            "Commit outcome unknown{}; reconcile before retry",
            batch_suffix(*batch_id)
        )),
        DbError::RecoveryRequired(_) => generic(
            "Recovery required: close and reopen the database before continuing".to_string(),
        ),
        DbError::Cancelled => plain(1317),
        // ER_OUTOFMEMORY.
        DbError::ResourceExceeded(_) => plain(1037),
        DbError::OutputBufferOverflow { .. } => plain(1105),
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
        DbError::Raised(raised) => plain(u16::try_from(raised.code).unwrap_or(u16::MAX)),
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
            (_, None) => (1264, format!("Out of range value at row {row}")),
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
            None => (1406, format!("Data too long for a column at row {row}")),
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
        // ER_WRONG_ARGUMENTS.
        DbError::WindowArgument { function, .. } => (
            1210,
            format!("Incorrect arguments to {}", function.to_lowercase()),
        ),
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
        // No MySQL number has a reference for these; the generic error carries
        // the condition's own words.
        DbError::Function(_) => plain(1105),
    }
}

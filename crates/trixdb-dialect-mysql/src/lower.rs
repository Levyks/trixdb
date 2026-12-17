//! MySQL expression lowering: variables, the calls whose arguments are not
//! plain values, the statement and session readings, JSON and its operators,
//! `GROUP_CONCAT` and the operators MySQL spells its own way.

use std::ops::ControlFlow;

use sqlparser::ast::{
    AssignmentTarget, BinaryOperator, Expr, Function, FunctionArg, FunctionArgExpr,
    FunctionArgumentClause, FunctionArguments, Ident, Insert, OnInsert, visit_expressions_mut,
};
use trixdb_core::{DataType, DbError, Value};
use trixdb_frontend_support::lower::{
    LowerHost, OrderedCall, SessionValue, call_name, json_call, ordered_call, reject_json_clauses,
    string_literal,
};
use trixdb_ir::Scope;
use trixdb_ir::expr::{
    AggregateFunc, AggregateSpec, BoundExpr, ConcatMode, JsonFunc, MySqlBasic, MySqlFunc,
    OrderedAggregate, ScalarFunc, TimeUnit, WindowOrderKey,
};

/// The parsed form of a MySQL INSERT conflict clause before column binding.
pub enum UpsertSyntax {
    Ignore,
    Replace,
    Update {
        row_alias: Option<String>,
        assignments: Vec<UpsertAssignment>,
    },
}

pub struct UpsertAssignment {
    pub column: String,
    pub value: Expr,
}

/// Extract MySQL conflict syntax from an INSERT AST. `allow` rejects the
/// clauses before inspection when the session does not accept MySQL upsert.
pub fn upsert_syntax(insert: &Insert, allow: bool) -> Result<Option<UpsertSyntax>, DbError> {
    if insert.on.is_none() && !insert.replace_into && !insert.ignore {
        return Ok(None);
    }
    if !allow {
        return Err(DbError::Unsupported(
            "ON DUPLICATE KEY UPDATE, REPLACE and INSERT IGNORE are MySQL syntax".into(),
        ));
    }
    let Some(on) = &insert.on else {
        return Ok(Some(if insert.replace_into {
            UpsertSyntax::Replace
        } else {
            UpsertSyntax::Ignore
        }));
    };
    let OnInsert::DuplicateKeyUpdate(assignments) = on else {
        return Err(DbError::Unsupported("ON CONFLICT is not supported".into()));
    };
    let row_alias = insert
        .insert_alias
        .as_ref()
        .and_then(|alias| alias.row_alias.0.last())
        .and_then(|part| part.as_ident())
        .map(crate::naming::normalize_ident);
    let mut parsed = Vec::with_capacity(assignments.len());
    for assignment in assignments {
        let AssignmentTarget::ColumnName(object) = &assignment.target else {
            return Err(DbError::Unsupported(
                "tuple assignments are not supported".into(),
            ));
        };
        let Some(column) = object.0.last().and_then(|part| part.as_ident()) else {
            return Err(DbError::Unsupported(
                "dynamic object name parts are not supported".into(),
            ));
        };
        parsed.push(UpsertAssignment {
            column: crate::naming::normalize_ident(column),
            value: assignment.value.clone(),
        });
    }
    Ok(Some(UpsertSyntax::Update {
        row_alias,
        assignments: parsed,
    }))
}

/// `@name` and `@@name`. MySQL reads no other bare name as a session value.
pub fn identifier<H: LowerHost + ?Sized>(
    host: &mut H,
    name: &str,
) -> Result<Option<BoundExpr>, DbError> {
    if let Some(variable) = name.strip_prefix("@@") {
        return host.variable(variable, true).map(Some);
    }
    match name.strip_prefix('@') {
        Some(variable) if !variable.starts_with('@') => host.variable(variable, false).map(Some),
        _ => Ok(None),
    }
}

/// The MySQL forms of `expr`; `None` leaves it to the shared binder.
pub fn expression<H: LowerHost + ?Sized>(
    host: &mut H,
    expr: &Expr,
    scope: &Scope,
) -> Result<Option<BoundExpr>, DbError> {
    match expr {
        Expr::Function(function) => call(host, function, scope),
        Expr::BinaryOp { left, op, right } => operator(host, left, op, right, scope),
        _ => Ok(None),
    }
}

fn operator<H: LowerHost + ?Sized>(
    host: &mut H,
    left: &Expr,
    op: &BinaryOperator,
    right: &Expr,
    scope: &Scope,
) -> Result<Option<BoundExpr>, DbError> {
    match op {
        BinaryOperator::Arrow | BinaryOperator::LongArrow => {
            let extracted = BoundExpr::scalar(
                ScalarFunc::Json(JsonFunc::Extract),
                vec![host.bind(left, scope)?, host.bind(right, scope)?],
            );
            Ok(Some(if matches!(op, BinaryOperator::LongArrow) {
                BoundExpr::scalar(ScalarFunc::Json(JsonFunc::Unquote), vec![extracted])
            } else {
                extracted
            }))
        }
        BinaryOperator::Spaceship | BinaryOperator::Xor | BinaryOperator::MyIntegerDivide => {
            let lowered = crate::grammar::lower_operator(left, op, right)
                .ok_or_else(|| DbError::Internal("unlowered operator".into()))??;
            host.bind(&lowered, scope).map(Some)
        }
        // MySQL's PIPES_AS_CONCAT sql mode is outside the supported subset.
        BinaryOperator::StringConcat => Err(DbError::Unsupported(
            "the `||` operator is not supported in MySQL mode; use CONCAT".into(),
        )),
        _ => Ok(None),
    }
}

fn call<H: LowerHost + ?Sized>(
    host: &mut H,
    function: &Function,
    scope: &Scope,
) -> Result<Option<BoundExpr>, DbError> {
    let Some((_, name)) = call_name(function) else {
        return Ok(None);
    };
    if let Some((func, min, max)) = crate::functions::json_function(&name) {
        reject_json_clauses(function, &name)?;
        let args = host.arguments(function, scope)?;
        return json_call(func, (min, max), &name, args).map(Some);
    }
    match name.as_str() {
        "LAST_INSERT_ID" => return Ok(Some(host.session_value(SessionValue::LastInsertId))),
        "ROW_COUNT" => return Ok(Some(host.session_value(SessionValue::RowCount))),
        _ => {}
    }
    if function.over.is_some() {
        return Ok(None);
    }
    special_arguments(host, function, &name, scope)
}

/// The names of the statement clock. All read one instant per statement, in
/// seconds unless the call asks for fraction digits.
const STATEMENT_CLOCKS: [&str; 5] = [
    "NOW",
    "CURRENT_TIMESTAMP",
    "LOCALTIME",
    "LOCALTIMESTAMP",
    "UTC_TIMESTAMP",
];

/// The fraction digits of `NOW(3)`: an integer literal from 0 to 6.
fn clock_digits(argument: &Expr) -> Result<u8, DbError> {
    let Expr::Value(value) = argument else {
        return Err(DbError::Syntax(format!(
            "`{argument}` is not a fractional seconds precision"
        )));
    };
    match &value.value {
        sqlparser::ast::Value::Number(digits, _) => digits
            .parse()
            .ok()
            .filter(|digits| *digits <= 6)
            .ok_or_else(|| {
                DbError::TypeMismatch(format!(
                    "too-big precision {digits} specified; maximum is 6"
                ))
            }),
        other => Err(DbError::Syntax(format!(
            "`{other}` is not a fractional seconds precision"
        ))),
    }
}

/// The calls whose arguments are not plain values, plus the statement clock
/// and session readings. `None` leaves the call to the builtin table.
fn special_arguments<H: LowerHost + ?Sized>(
    host: &mut H,
    function: &Function,
    name: &str,
    scope: &Scope,
) -> Result<Option<BoundExpr>, DbError> {
    let args: Vec<&Expr> = match &function.args {
        FunctionArguments::List(list) => list
            .args
            .iter()
            .filter_map(|arg| match arg {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => Some(expr),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let wrong_arguments = || DbError::TypeMismatch(format!("wrong arguments to function {name}"));
    let call =
        |func: MySqlFunc, args: Vec<BoundExpr>| BoundExpr::scalar(ScalarFunc::MySql(func), args);
    Ok(Some(match (name, args.len()) {
        (clock, 0 | 1) if STATEMENT_CLOCKS.contains(&clock) => {
            let digits = match args.first() {
                Some(digits) => clock_digits(digits)?,
                None => 0,
            };
            host.session_value(SessionValue::ClockTruncated(digits))
        }
        ("CURDATE" | "CURRENT_DATE", 0) if host.defining() => {
            let now = host.session_value(SessionValue::Clock);
            call(MySqlFunc::Basic(MySqlBasic::Date), vec![now])
        }
        ("CURDATE" | "CURRENT_DATE", 0) => {
            let instant = host.baked_instant();
            BoundExpr::literal(Value::Timestamp(
                instant - instant.rem_euclid(86_400_000_000),
            ))
        }
        // Without a selection tables live in the default namespace, but the
        // client never chose it.
        ("DATABASE" | "SCHEMA", 0) => BoundExpr::literal(
            host.selected_schema()
                .map_or(Value::Null, |schema| Value::Varchar(schema.to_lowercase())),
        ),
        ("VERSION", 0) => string_literal(crate::variables::SERVER_VERSION),
        ("USER" | "CURRENT_USER" | "SESSION_USER" | "SYSTEM_USER", 0) if host.defining() => {
            BoundExpr::scalar(
                ScalarFunc::Concat(ConcatMode::MysqlPropagateNull),
                vec![
                    BoundExpr::runtime_slot(
                        trixdb_ir::RuntimeSlot::User,
                        DataType::Varchar { max_len: None },
                    ),
                    string_literal("@%"),
                ],
            )
        }
        ("USER" | "CURRENT_USER" | "SESSION_USER" | "SYSTEM_USER", 0) => {
            host.mark_unreusable();
            string_literal(format!("{}@%", host.user_name()))
        }
        ("CONNECTION_ID", 0) => BoundExpr::literal(Value::Int64(1)),
        ("UNIX_TIMESTAMP", 0) => {
            let now = host.session_value(SessionValue::Clock);
            call(MySqlFunc::UnixTimestamp, vec![now])
        }
        ("UNIX_TIMESTAMP", 1) => {
            let date = host.bind(args[0], scope)?;
            call(MySqlFunc::UnixTimestamp, vec![date])
        }
        ("TIMESTAMPDIFF", 3) => {
            let Expr::Identifier(unit) = args[0] else {
                return Err(wrong_arguments());
            };
            let unit = TimeUnit::parse(&unit.value).ok_or_else(wrong_arguments)?;
            let bounds = vec![host.bind(args[1], scope)?, host.bind(args[2], scope)?];
            call(MySqlFunc::TimestampDiff(unit), bounds)
        }
        ("DATE_ADD" | "ADDDATE" | "DATE_SUB" | "SUBDATE", 2) => {
            let sign = if name.contains("SUB") { -1 } else { 1 };
            let Expr::Interval(interval) = args[1] else {
                return Err(wrong_arguments());
            };
            let unit = interval
                .leading_field
                .as_ref()
                .filter(|_| interval.last_field.is_none())
                .and_then(|field| TimeUnit::parse(&field.to_string()))
                .ok_or_else(|| {
                    DbError::Unsupported("this INTERVAL unit is not supported".into())
                })?;
            let date = host.bind(args[0], scope)?;
            let count = host.bind(&interval.value, scope)?;
            call(MySqlFunc::DateAdd { unit, sign }, vec![date, count])
        }
        _ => return Ok(None),
    }))
}

/// `VALUES(c)` in `ON DUPLICATE KEY UPDATE` reads column `c` of the rejected
/// row, which the engine exposes under `rejected_row`.
pub fn rejected_row_values(mut expr: Expr, rejected_row: &str) -> Expr {
    let _ = visit_expressions_mut(&mut expr, |node| {
        if let Expr::Function(function) = node
            && function.name.to_string().eq_ignore_ascii_case("VALUES")
            && let FunctionArguments::List(list) = &function.args
            && let [FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Identifier(column)))] =
                list.args.as_slice()
        {
            *node = Expr::CompoundIdentifier(vec![
                Ident::with_quote('`', rejected_row),
                column.clone(),
            ]);
        }
        ControlFlow::<()>::Continue(())
    });
    expr
}

/// `GROUP_CONCAT`.
pub fn ordered_aggregate<H: LowerHost + ?Sized>(
    host: &mut H,
    function: &Function,
    name: &str,
    scope: &Scope,
) -> Result<AggregateSpec, DbError> {
    let OrderedCall {
        mut args,
        mut keys,
        distinct,
    } = ordered_call(host, function, name, scope, |desc| {
        crate::SEMANTICS.nulls_first(desc)
    })?;
    let wrong_arguments =
        || DbError::Rule(trixdb_core::Rule::FunctionArgumentCount(name.to_string()));
    let FunctionArguments::List(list) = &function.args else {
        return Err(wrong_arguments());
    };
    if args.len() != 1 || distinct {
        return Err(DbError::Unsupported(
            "GROUP_CONCAT takes one expression without DISTINCT".into(),
        ));
    }
    let mut separator = ",".to_string();
    for clause in &list.clauses {
        match clause {
            FunctionArgumentClause::Separator(value) => {
                separator = match &value.value {
                    sqlparser::ast::Value::SingleQuotedString(text)
                    | sqlparser::ast::Value::DoubleQuotedString(text) => text.clone(),
                    _ => return Err(wrong_arguments()),
                };
            }
            FunctionArgumentClause::OrderBy(order) => {
                for key in order {
                    let desc = key.options.asc == Some(false);
                    keys.push(WindowOrderKey {
                        expr: host.bind(&key.expr, scope)?,
                        desc,
                        nulls_first: !desc,
                    });
                }
            }
            _ => return Err(wrong_arguments()),
        }
    }
    Ok(AggregateSpec {
        func: AggregateFunc::ListAgg,
        arg: Some(Box::new(args.swap_remove(0))),
        distinct,
        ordered: Some(Box::new(OrderedAggregate {
            separator,
            fraction: 0.0,
            keys,
        })),
    })
}

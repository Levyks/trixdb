//! Oracle expression lowering: session and statement names, the zoned clock
//! calls, `SYS_CONTEXT`, `DBMS_LOB`, the hierarchy path forms, JSON clauses,
//! ordered aggregates, `AT TIME ZONE` and `DATE` arithmetic.

use sqlparser::ast::{BinaryOperator, DataType as AstDataType, Expr, Function, Ident};
use trixdb_core::{DataType, DbError, Value};
use trixdb_frontend_support::lower::{
    LowerHost, OrderedCall, SessionValue, call_name, json_call, ordered_call, reject_json_clauses,
    string_literal,
};
use trixdb_ir::Scope;
use trixdb_ir::expr::{
    AggregateFunc, AggregateSpec, BoundExpr, ExprKind, KeepInner, OracleFunc, OrderedAggregate,
    ScalarFunc, WindowOrderKey,
};

/// A `DATE` literal or clock reading is described as `DATE`; the value
/// representation is shared with timestamps.
fn as_date(expr: BoundExpr) -> BoundExpr {
    BoundExpr::cast(expr, DataType::Date)
}

/// An unquoted name read without parentheses; `name` is its folded spelling.
/// `None` leaves it to column resolution.
pub fn identifier<H: LowerHost + ?Sized>(
    host: &mut H,
    name: &str,
    scope: &Scope,
) -> Option<BoundExpr> {
    // A column shadows `UID` and `USER`.
    let shadowed = || scope.resolve(None, name).is_ok();
    Some(match name {
        "SYSDATE" | "CURRENT_DATE" => as_date(host.session_value(SessionValue::Clock)),
        "SYSTIMESTAMP" => host.session_value(SessionValue::UtcZonedClock),
        "CURRENT_TIMESTAMP" => host.session_value(SessionValue::SessionZonedClock),
        "LOCALTIMESTAMP" => host.session_value(SessionValue::Clock),
        // The stable catalog id of the session user.
        "UID" if !shadowed() => host.session_value(SessionValue::UserId),
        "USER" if !shadowed() => host.session_value(SessionValue::UserName),
        // The database stores UTC.
        "DBTIMEZONE" => string_literal("+00:00"),
        "SESSIONTIMEZONE" => host.session_value(SessionValue::TimeZone),
        _ => return None,
    })
}

/// The Oracle forms of `expr`; `None` leaves it to the shared binder.
pub fn expression<H: LowerHost + ?Sized>(
    host: &mut H,
    expr: &Expr,
    scope: &Scope,
) -> Result<Option<BoundExpr>, DbError> {
    match expr {
        Expr::Function(function) => call(host, function, scope),
        Expr::Prior(inner) => host.prior(inner).map(Some),
        // Query blocks rewrite `(+)` before binding; elsewhere it has no join.
        Expr::OuterJoin(_) => Err(DbError::Unsupported(
            "Oracle (+) outer-join syntax is not supported; use ANSI OUTER JOIN".into(),
        )),
        Expr::Prefixed { prefix, .. } if prefix.value.eq_ignore_ascii_case("CONNECT_BY_ROOT") => {
            host.hierarchy_column(expr, scope).map(Some)
        }
        Expr::AtTimeZone {
            timestamp,
            time_zone,
        } => Ok(Some(BoundExpr::scalar(
            ScalarFunc::Oracle(OracleFunc::AtTimeZone),
            vec![host.bind(timestamp, scope)?, host.bind(time_zone, scope)?],
        ))),
        _ => Ok(None),
    }
}

fn call<H: LowerHost + ?Sized>(
    host: &mut H,
    function: &Function,
    scope: &Scope,
) -> Result<Option<BoundExpr>, DbError> {
    let Some((qualifier, name)) = call_name(function) else {
        return Ok(None);
    };
    if let Some(bound) = json(host, function, &name, scope)? {
        return Ok(Some(bound));
    }
    if qualifier.is_some_and(|q| q.eq_ignore_ascii_case("DBMS_LOB")) {
        return dbms_lob(host, function, &name, scope).map(Some);
    }
    if name == "SYS_CONNECT_BY_PATH" {
        return host
            .hierarchy_column(&Expr::Function(function.clone()), scope)
            .map(Some);
    }
    if function.over.is_some() {
        return Ok(None);
    }
    Ok(match name.as_str() {
        "SYS_CONTEXT" => Some(sys_context(host, function, scope)?),
        // Both carry a zone, unlike the other clock names.
        "SYSTIMESTAMP" => Some(host.session_value(SessionValue::UtcZonedClock)),
        "CURRENT_TIMESTAMP" => Some(host.session_value(SessionValue::SessionZonedClock)),
        // The clock calls, which `CURRENT_DATE` describes as a `DATE`.
        "SYSDATE" | "CURRENT_DATE" if host.arguments(function, scope)?.is_empty() => {
            Some(as_date(host.session_value(SessionValue::Clock)))
        }
        _ => None,
    })
}

fn json<H: LowerHost + ?Sized>(
    host: &mut H,
    function: &Function,
    name: &str,
    scope: &Scope,
) -> Result<Option<BoundExpr>, DbError> {
    let Some((func, min, max)) = crate::functions::json_function(name) else {
        return Ok(None);
    };
    reject_json_clauses(function, name)?;
    let mut args = host.arguments(function, scope)?;
    if let Some(ExprKind::Literal(Value::Varchar(text))) = args.get(2).map(BoundExpr::node)
        && let Some(clauses) = crate::json_clause::lower(text)
    {
        let clauses = clauses?;
        args.truncate(2);
        args.push(string_literal(clauses.spec));
        for default in &clauses.defaults {
            args.push(host.bind(default, scope)?);
        }
        let call = BoundExpr::scalar(ScalarFunc::Json(func), args);
        return Ok(Some(match &clauses.returning {
            Some(data_type) => BoundExpr::cast(call, crate::types::convert_data_type(data_type)?),
            None => call,
        }));
    }
    json_call(func, (min, max), name, args).map(Some)
}

/// The `DBMS_LOB` readers, which are the string builtins on this engine's
/// character values. `SUBSTR` takes the amount before the offset.
fn dbms_lob<H: LowerHost + ?Sized>(
    host: &mut H,
    function: &Function,
    name: &str,
    scope: &Scope,
) -> Result<BoundExpr, DbError> {
    let mut args = host.arguments(function, scope)?;
    let func = match (name, args.len()) {
        ("GETLENGTH", 1) => ScalarFunc::Length,
        ("INSTR", 2..=4) => ScalarFunc::Instr,
        ("SUBSTR", 1..=3) => {
            let amount = if args.len() > 1 {
                args.remove(1)
            } else {
                BoundExpr::literal(Value::Int64(32767))
            };
            if args.len() == 1 {
                args.push(BoundExpr::literal(Value::Int64(1)));
            }
            args.push(amount);
            ScalarFunc::Substr
        }
        _ => {
            return Err(DbError::Unsupported(format!(
                "DBMS_LOB.{name} is not supported"
            )));
        }
    };
    Ok(BoundExpr::scalar(func, args))
}

/// `SYS_CONTEXT('USERENV', key)` for the keys the engine can answer.
fn sys_context<H: LowerHost + ?Sized>(
    host: &mut H,
    function: &Function,
    scope: &Scope,
) -> Result<BoundExpr, DbError> {
    let args = host.arguments(function, scope)?;
    if args.len() != 2 {
        return Err(DbError::TypeMismatch(
            "SYS_CONTEXT expects 2 arguments".into(),
        ));
    }
    let literal_string = |expr: &BoundExpr| -> Result<String, DbError> {
        match expr.node() {
            ExprKind::Literal(Value::Varchar(text)) => Ok(text.to_uppercase()),
            _ => Err(DbError::Unsupported(
                "SYS_CONTEXT arguments must be string literals".into(),
            )),
        }
    };
    let namespace = literal_string(&args[0])?;
    let key = literal_string(&args[1])?;
    if namespace != "USERENV" {
        return Err(DbError::Unsupported(format!(
            "SYS_CONTEXT namespace `{namespace}` is not supported"
        )));
    }
    match key.as_str() {
        "CURRENT_SCHEMA" | "SESSION_SCHEMA" => Ok(host.session_value(SessionValue::CurrentSchema)),
        "SESSION_USER" | "CURRENT_USER" | "AUTHENTICATED_IDENTITY" => {
            Ok(host.session_value(SessionValue::UserName))
        }
        other => Err(DbError::Unsupported(format!(
            "SYS_CONTEXT parameter `{other}` is not supported"
        ))),
    }
}

/// A conversion without a format uses the session's NLS format.
pub fn default_arguments<H: LowerHost + ?Sized>(host: &H, name: &str, args: &mut Vec<BoundExpr>) {
    if args.len() != 1 {
        return;
    }
    let format = match name {
        "TO_DATE" => host.date_format(),
        "TO_TIMESTAMP" => host.timestamp_format(),
        _ => None,
    };
    if let Some(format) = format {
        args.push(string_literal(format));
    }
}

/// `+` and `-` between a date and a number of days, or two dates. Returns the
/// operands unchanged when the operator is not date arithmetic.
pub fn temporal_arithmetic(
    written: (&Expr, &Expr),
    op: &BinaryOperator,
    left: BoundExpr,
    right: BoundExpr,
) -> Result<BoundExpr, (BoundExpr, BoundExpr)> {
    let days = |expr: &BoundExpr| {
        matches!(expr.node(), ExprKind::Literal(Value::Null))
            || matches!(
                expr.data_type(),
                DataType::Int64 | DataType::Decimal { .. } | DataType::Float64
            )
    };
    let temporal = |expr: &BoundExpr| expr.data_type().is_temporal();
    let scalar = |func, args| BoundExpr::scalar(func, args);
    match op {
        BinaryOperator::Plus if temporal(&left) && days(&right) => {
            Ok(scalar(ScalarFunc::DateAddDays, vec![left, right]))
        }
        BinaryOperator::Plus if days(&left) && temporal(&right) => {
            Ok(scalar(ScalarFunc::DateAddDays, vec![right, left]))
        }
        BinaryOperator::Minus if temporal(&left) && temporal(&right) => {
            // Two DATEs differ by a number of days; with a TIMESTAMP
            // operand, by an interval.
            let func = if is_timestamp(written.0, &left) || is_timestamp(written.1, &right) {
                ScalarFunc::TimestampDiff
            } else {
                ScalarFunc::DateDiffDays
            };
            Ok(scalar(func, vec![left, right]))
        }
        BinaryOperator::Minus if temporal(&left) && days(&right) => {
            Ok(scalar(ScalarFunc::DateSubDays, vec![left, right]))
        }
        _ => Err((left, right)),
    }
}

/// Whether an operand is a `TIMESTAMP` rather than a `DATE`. Both literal
/// forms bind to the same value, so the written form is consulted.
fn is_timestamp(written: &Expr, bound: &BoundExpr) -> bool {
    match written {
        Expr::Nested(inner) => return is_timestamp(inner, bound),
        Expr::TypedString(typed) => {
            return matches!(typed.data_type, AstDataType::Timestamp(..));
        }
        Expr::Identifier(Ident { value, .. })
            if value.eq_ignore_ascii_case("SYSTIMESTAMP")
                || value.eq_ignore_ascii_case("CURRENT_TIMESTAMP")
                || value.eq_ignore_ascii_case("LOCALTIMESTAMP") =>
        {
            return true;
        }
        _ => {}
    }
    matches!(
        bound.node(),
        ExprKind::Column {
            data_type: DataType::Timestamp { .. }
                | DataType::TimestampTz { .. }
                | DataType::TimestampLtz { .. },
            ..
        } | ExprKind::Cast {
            data_type: DataType::Timestamp { .. } | DataType::TimestampTz { .. },
            ..
        } | ExprKind::Scalar {
            func: ScalarFunc::ToTimestamp,
            ..
        }
    )
}

/// `LISTAGG`, `MEDIAN`, the percentiles and `KEEP (DENSE_RANK ...)`.
pub fn ordered_aggregate<H: LowerHost + ?Sized>(
    host: &mut H,
    function: &Function,
    name: &str,
    scope: &Scope,
) -> Result<AggregateSpec, DbError> {
    let OrderedCall {
        mut args,
        keys,
        distinct,
    } = ordered_call(host, function, name, scope, |desc| {
        crate::SEMANTICS.nulls_first(desc)
    })?;
    let wrong_arguments =
        || DbError::Rule(trixdb_core::Rule::FunctionArgumentCount(name.to_string()));
    let (func, arg, separator, fraction, keys) = match name {
        "LISTAGG" => {
            if args.is_empty() || args.len() > 2 {
                return Err(wrong_arguments());
            }
            let separator = match args.get(1).map(BoundExpr::node) {
                None | Some(ExprKind::Literal(Value::Null)) => String::new(),
                Some(ExprKind::Literal(Value::Varchar(text))) => text.clone(),
                Some(_) => {
                    return Err(DbError::Unsupported(
                        "the LISTAGG delimiter must be a literal".into(),
                    ));
                }
            };
            (
                AggregateFunc::ListAgg,
                args.swap_remove(0),
                separator,
                0.0,
                keys,
            )
        }
        "MEDIAN" => {
            if args.len() != 1 || !keys.is_empty() {
                return Err(wrong_arguments());
            }
            let arg = args.remove(0);
            let keys = vec![WindowOrderKey {
                expr: arg.clone(),
                desc: false,
                nulls_first: false,
            }];
            let func = AggregateFunc::Percentile { continuous: true };
            (func, arg, String::new(), 0.5, keys)
        }
        _ => {
            if let Some((first, inner)) = keep_aggregate(name) {
                if args.len() != 1 || keys.is_empty() {
                    return Err(wrong_arguments());
                }
                (
                    AggregateFunc::Keep { first, inner },
                    args.remove(0),
                    String::new(),
                    0.0,
                    keys,
                )
            } else {
                if args.len() != 1 || keys.len() != 1 {
                    return Err(wrong_arguments());
                }
                let fraction = match args[0].node() {
                    ExprKind::Literal(Value::Int64(v)) => Some(*v as f64),
                    ExprKind::Literal(Value::Decimal(v)) => Some(v.to_f64()),
                    ExprKind::Literal(Value::Float64(v)) => Some(*v),
                    _ => None,
                }
                .filter(|v| (0.0..=1.0).contains(v))
                .ok_or_else(|| {
                    DbError::Rule(trixdb_core::Rule::PercentileFraction(name.to_string()))
                })?;
                let func = AggregateFunc::Percentile {
                    continuous: name == "PERCENTILE_CONT",
                };
                (func, keys[0].expr.clone(), String::new(), fraction, keys)
            }
        }
    };
    Ok(AggregateSpec {
        func,
        arg: Some(Box::new(arg)),
        distinct,
        ordered: Some(Box::new(OrderedAggregate {
            separator,
            fraction,
            keys,
        })),
    })
}

/// `KEEP_FIRST_MAX` and its siblings: the internal spelling the grammar gives
/// `MAX(x) KEEP (DENSE_RANK FIRST ORDER BY ...)`.
fn keep_aggregate(name: &str) -> Option<(bool, KeepInner)> {
    let (first, rest) = if let Some(rest) = name.strip_prefix("KEEP_FIRST_") {
        (true, rest)
    } else {
        (false, name.strip_prefix("KEEP_LAST_")?)
    };
    let inner = match rest {
        "COUNT" => KeepInner::Count,
        "SUM" => KeepInner::Sum,
        "MIN" => KeepInner::Min,
        "MAX" => KeepInner::Max,
        "AVG" => KeepInner::Avg,
        _ => return None,
    };
    Some((first, inner))
}

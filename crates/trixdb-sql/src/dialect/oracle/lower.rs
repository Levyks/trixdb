//! Oracle expression lowering: session and statement names, the zoned clock
//! calls, `SYS_CONTEXT`, `DBMS_LOB`, the hierarchy path forms, JSON clauses,
//! ordered aggregates, `AT TIME ZONE` and `DATE` arithmetic.

use sqlparser::ast::{
    BinaryOperator, DataType as AstDataType, DateTimeField, Expr, Function, FunctionArg,
    FunctionArgExpr, FunctionArgOperator, FunctionArgumentClause, FunctionArguments, Ident,
    Interval, JsonNullClause, Value as AstValue,
};
use trixdb_core::{
    DataType, DatetimeFault, DbError, FunctionFault, Release, TextKind, TextType, Value,
};
use crate::frontend::lower::{
    LowerHost, OrderedCall, SessionValue, call_name, json_call, ordered_call, reject_json_clauses,
    string_literal,
};
use trixdb_ir::Scope;
use trixdb_ir::expr::{
    AggregateFunc, AggregateSpec, BoundExpr, CONSTRUCTOR_MARK, ExprKind, ExtractField,
    IntervalField, JsonFunc, KeepInner, OracleFunc, OrderedAggregate, ScalarFunc, WindowOrderKey,
    datetime_literal, interval_literal,
};

use crate::dialect::oracle::raise;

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
        "BINARY_DOUBLE_NAN" | "BINARY_FLOAT_NAN" if !shadowed() => {
            BoundExpr::literal(Value::Float64(f64::NAN))
        }
        "BINARY_DOUBLE_INFINITY" | "BINARY_FLOAT_INFINITY" if !shadowed() => {
            BoundExpr::literal(Value::Float64(f64::INFINITY))
        }
        // The stable catalog id of the session user.
        "UID" if !shadowed() => host.session_value(SessionValue::UserId),
        "USER" if !shadowed() => varchar2(host.session_value(SessionValue::UserName)),
        // The database stores UTC.
        "DBTIMEZONE" => varchar2(string_literal("+00:00")),
        "SESSIONTIMEZONE" => varchar2(host.session_value(SessionValue::TimeZone)),
        _ => return None,
    })
}

/// Names 11g has no function or literal for.
fn refuse_newer_name(expr: &Expr) -> Result<(), DbError> {
    let name = match expr {
        Expr::Function(function) => match function.name.0.as_slice() {
            [part] => part.as_ident().map(|ident| ident.value.to_uppercase()),
            _ => None,
        }
        .filter(|name| crate::dialect::oracle::release::is_newer_function(name)),
        Expr::Value(value) => match value.value {
            sqlparser::ast::Value::Boolean(true) => Some("TRUE".to_string()),
            sqlparser::ast::Value::Boolean(false) => Some("FALSE".to_string()),
            _ => None,
        },
        _ => None,
    };
    match name {
        Some(name) => Err(raise::unknown_function(&name)),
        None => Ok(()),
    }
}

/// The Oracle forms of `expr`; `None` leaves it to the shared binder.
pub fn expression<H: LowerHost + ?Sized>(
    host: &mut H,
    expr: &Expr,
    scope: &Scope,
) -> Result<Option<BoundExpr>, DbError> {
    if host.release() == Release::Oracle11 {
        refuse_newer_name(expr)?;
    }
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
        } => {
            let value = host.bind(timestamp, scope)?;
            let zone = host.bind(time_zone, scope)?;
            let session = string_literal(host.time_zone());
            Ok(Some(BoundExpr::scalar(
                ScalarFunc::Oracle(OracleFunc::AtTimeZone),
                vec![value, zone, session],
            )))
        }
        Expr::TypedString(typed)
            if matches!(
                typed.data_type,
                AstDataType::Date | AstDataType::Timestamp(None, _)
            ) =>
        {
            let text = typed.value.value.clone().into_string().unwrap_or_default();
            let timestamp = typed.data_type != AstDataType::Date;
            let value = datetime_literal(&text, timestamp)?;
            let data_type = match value {
                Value::TimestampTz { .. } => DataType::TimestampTz { precision: 9 },
                _ if timestamp => DataType::Timestamp { precision: 9 },
                _ => DataType::Date,
            };
            Ok(Some(BoundExpr::cast(BoundExpr::literal(value), data_type)))
        }
        Expr::Value(value) => match &value.value {
            AstValue::NationalStringLiteral(text) => Ok(Some(national_literal(text))),
            AstValue::NationalQuoteDelimitedStringLiteral(text) => {
                Ok(Some(national_literal(&text.value)))
            }
            _ => Ok(None),
        },
        Expr::Interval(interval) => interval_expression(interval).map(Some),
        Expr::Extract { field, expr, .. } => {
            let value = host.bind(expr, scope)?;
            extract(field, value).map(Some)
        }
        Expr::Substring {
            shorthand: false, ..
        } => Err(raise::unknown_function("SUBSTRING")),
        Expr::Position { .. } => Err(raise::unknown_function("POSITION")),
        Expr::Trim {
            trim_what: Some(what),
            ..
        } if matches!(
            what.as_ref(),
            Expr::Value(value)
                if value.value.clone().into_string().is_some_and(|set| set.chars().count() > 1)
        ) =>
        {
            Err(raise::trim_set_too_long())
        }
        // `SUBSTR` parses to this node; `SUBSTRING` is no Oracle function.
        Expr::Substring {
            expr: text,
            substring_from: Some(from),
            substring_for,
            shorthand: true,
            ..
        } => {
            let mut args = vec![host.bind(text, scope)?, host.bind(from, scope)?];
            if let Some(length) = substring_for {
                args.push(host.bind(length, scope)?);
            }
            crate::dialect::oracle::builtins::call(host, "SUBSTR", args).transpose()
        }
        _ => Ok(None),
    }
}

/// A national literal is an `NCHAR` value; keep its character-set form in the
/// expression's described type without changing its text.
fn national_literal(text: &str) -> BoundExpr {
    let len = u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
    let ty = DataType::Text(TextType::new(TextKind::Nchar, Some(len), false));
    let value = if text.is_empty() {
        Value::Null
    } else {
        Value::Varchar(text.to_string())
    };
    BoundExpr::cast(BoundExpr::literal(value), ty)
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
        "SYS_CONTEXT" => Some(varchar2(sys_context(host, function, scope)?)),
        // Both carry a zone, unlike the other clock names.
        "SYSTIMESTAMP" => Some(host.session_value(SessionValue::UtcZonedClock)),
        "CURRENT_TIMESTAMP" => Some(host.session_value(SessionValue::SessionZonedClock)),
        // The clock calls, which `CURRENT_DATE` describes as a `DATE`.
        "SYSDATE" | "CURRENT_DATE" if host.arguments(function, scope)?.is_empty() => {
            Some(as_date(host.session_value(SessionValue::Clock)))
        }
        builtin if crate::dialect::oracle::builtins::is_builtin(builtin) => {
            let args = host.arguments(function, scope)?;
            crate::dialect::oracle::builtins::call(host, builtin, args).transpose()?
        }
        // Names of the shared table that Oracle has no function for.
        foreign @ ("LEFT" | "RIGHT" | "POW" | "CEILING" | "SUBSTRING") if qualifier.is_none() => {
            return Err(raise::unknown_function(foreign));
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
    if name == "JSON_OBJECT" || name == "JSON_ARRAY" {
        return json_constructor(host, function, name, scope).map(Some);
    }
    let Some((func, min, max)) = crate::dialect::oracle::functions::json_function(name) else {
        return Ok(None);
    };
    reject_json_clauses(function, name)?;
    let mut args = host.arguments(function, scope)?;
    if let Some(ExprKind::Literal(Value::Varchar(text))) = args.get(2).map(BoundExpr::node)
        && let Some(clauses) = crate::dialect::oracle::json_clause::lower(text)
    {
        let clauses = clauses?;
        args.truncate(2);
        args.push(string_literal(clauses.spec));
        for default in &clauses.defaults {
            args.push(host.bind(default, scope)?);
        }
        let call = BoundExpr::scalar(ScalarFunc::Json(func), args);
        return Ok(Some(match &clauses.returning {
            Some(data_type) => BoundExpr::cast(call, crate::dialect::oracle::types::convert_data_type(data_type)?),
            None => call,
        }));
    }
    json_call(func, (min, max), name, args).map(Some)
}

fn json_constructor<H: LowerHost + ?Sized>(
    host: &mut H,
    function: &Function,
    name: &str,
    scope: &Scope,
) -> Result<BoundExpr, DbError> {
    let object = name == "JSON_OBJECT";
    let FunctionArguments::List(list) = &function.args else {
        return Err(DbError::Unsupported(format!(
            "{name} requires an argument list"
        )));
    };
    if list.duplicate_treatment.is_some() {
        return Err(DbError::Unsupported(format!(
            "{name} does not support DISTINCT or ALL"
        )));
    }
    let mut absent_on_null = !object;
    let mut returning = None;
    for clause in &list.clauses {
        match clause {
            FunctionArgumentClause::JsonNullClause(JsonNullClause::AbsentOnNull) => {
                absent_on_null = true;
            }
            FunctionArgumentClause::JsonNullClause(JsonNullClause::NullOnNull) => {
                absent_on_null = false;
            }
            FunctionArgumentClause::JsonReturningClause(clause) => {
                returning = Some(crate::dialect::oracle::types::convert_data_type(&clause.data_type)?);
            }
            other => {
                return Err(DbError::Unsupported(format!(
                    "{name} clause `{other}` is not supported"
                )));
            }
        }
    }
    let mut args = vec![string_literal(format!(
        "{CONSTRUCTOR_MARK}{}",
        if absent_on_null { "ABSENT" } else { "NULL" }
    ))];
    for arg in &list.args {
        match arg {
            FunctionArg::Named {
                name: key,
                arg,
                operator,
            } => {
                if !object {
                    return Err(DbError::Unsupported(
                        "JSON_ARRAY does not accept named arguments".into(),
                    ));
                }
                if *operator != FunctionArgOperator::Value {
                    return Err(DbError::Unsupported(
                        "JSON_OBJECT requires the VALUE keyword".into(),
                    ));
                }
                let FunctionArgExpr::Expr(value) = arg else {
                    return Err(DbError::Unsupported(
                        "JSON_OBJECT VALUE must be an expression".into(),
                    ));
                };
                let key_expr = if key.quote_style == Some('\'') {
                    string_literal(key.value.clone())
                } else {
                    host.bind(&Expr::Identifier(key.clone()), scope)?
                };
                args.push(key_expr);
                args.push(host.bind(value, scope)?);
            }
            FunctionArg::ExprNamed {
                name: key,
                arg,
                operator,
            } => {
                if !object || *operator != FunctionArgOperator::Value {
                    return Err(DbError::Unsupported(
                        "JSON_OBJECT requires KEY expression VALUE expression".into(),
                    ));
                }
                let FunctionArgExpr::Expr(value) = arg else {
                    return Err(DbError::Unsupported(
                        "JSON_OBJECT VALUE must be an expression".into(),
                    ));
                };
                args.push(host.bind(key, scope)?);
                args.push(host.bind(value, scope)?);
            }
            FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => {
                if object {
                    // Column-entry keys keep the spelling the query uses,
                    // even though column resolution folds unquoted names.
                    let key = match expr {
                        Expr::Identifier(ident) => Some(ident.value.clone()),
                        Expr::CompoundIdentifier(parts) => {
                            parts.last().map(|ident| ident.value.clone())
                        }
                        _ => None,
                    };
                    let Some(key) = key else {
                        return Err(crate::dialect::oracle::raise::refused(2000, "missing VALUE keyword"));
                    };
                    args.push(string_literal(key));
                    args.push(host.bind(expr, scope)?);
                } else {
                    args.push(host.bind(expr, scope)?);
                }
            }
            FunctionArg::Unnamed(FunctionArgExpr::Wildcard) => {
                if !object {
                    return Err(crate::dialect::oracle::raise::refused(936, "missing expression"));
                }
                add_wildcard_columns(host, &mut args, scope, None);
            }
            FunctionArg::Unnamed(FunctionArgExpr::QualifiedWildcard(object_name)) => {
                if !object {
                    return Err(crate::dialect::oracle::raise::refused(936, "missing expression"));
                }
                let Some(ident) = object_name.0.last().and_then(|part| part.as_ident()) else {
                    return Err(DbError::Unsupported(
                        "JSON_OBJECT wildcard qualifier".into(),
                    ));
                };
                let qualifier = crate::dialect::oracle::naming::normalize_ident(ident);
                let before = args.len();
                add_wildcard_columns(host, &mut args, scope, Some(&qualifier));
                if args.len() == before {
                    return Err(DbError::TableNotFound(format!(
                        "wildcard qualifier `{qualifier}`"
                    )));
                }
            }
            FunctionArg::Unnamed(FunctionArgExpr::WildcardWithOptions(_)) => {
                return Err(DbError::Unsupported(
                    "JSON_OBJECT wildcard options are not supported".into(),
                ));
            }
        }
    }
    let call = BoundExpr::scalar(
        ScalarFunc::Json(if object {
            JsonFunc::Object
        } else {
            JsonFunc::Array
        }),
        args,
    );
    Ok(match returning {
        Some(data_type) => BoundExpr::cast(call, data_type),
        None => call,
    })
}

fn add_wildcard_columns<H: LowerHost + ?Sized>(
    host: &H,
    args: &mut Vec<BoundExpr>,
    scope: &Scope,
    qualifier: Option<&str>,
) {
    for (index, column) in scope.columns.iter().enumerate() {
        if column.depth != 0 || column.hidden || column.invisible {
            continue;
        }
        if qualifier.is_some_and(|qualifier| column.qualifier.as_deref() != Some(qualifier)) {
            continue;
        }
        args.push(string_literal(column.name.clone()));
        args.push(host.column_read(index, column));
    }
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
        ("INSTR", 2..=4) => ScalarFunc::Oracle(OracleFunc::Instr { bytes: false }),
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
            ScalarFunc::Oracle(OracleFunc::Substr { bytes: false })
        }
        _ => {
            return Err(DbError::Unsupported(format!(
                "DBMS_LOB.{name} is not supported"
            )));
        }
    };
    Ok(BoundExpr::scalar(func, args))
}

/// A text value the server computes, such as `USER` or `SYS_CONTEXT`, which
/// Oracle describes as `VARCHAR2` where a string literal would be `CHAR`. The
/// value may be a session slot that a cached plan later fills in as a
/// literal, so the type is pinned either way.
fn varchar2(expr: BoundExpr) -> BoundExpr {
    if expr.data_type().is_text() {
        BoundExpr::cast(expr, DataType::Varchar { max_len: None })
    } else {
        expr
    }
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
                DataType::Int64
                    | DataType::Decimal { .. }
                    | DataType::BinaryDecimal { .. }
                    | DataType::Float64
                    | DataType::Float32
            )
    };
    let temporal = |expr: &BoundExpr| expr.data_type().is_temporal();
    let interval = |expr: &BoundExpr| expr.data_type().is_interval();
    let scaled = |interval, by, divide| {
        BoundExpr::scalar(
            ScalarFunc::Oracle(OracleFunc::ScaleInterval { divide }),
            vec![interval, by],
        )
    };
    let scalar = |func, args| BoundExpr::scalar(func, args);
    // Whatever the datetime was, a number of days moves it to a `DATE`.
    let moved = |func, args| as_date(scalar(func, args));
    match op {
        BinaryOperator::Plus | BinaryOperator::Minus if interval(&left) && interval(&right) => {
            // The result has room for any leading field.
            let (days, months) = (
                DataType::IntervalDs {
                    day_precision: 9,
                    fraction_precision: 9,
                },
                DataType::IntervalYm { precision: 9 },
            );
            let data_type = match (left.data_type(), right.data_type()) {
                (DataType::IntervalDs { .. }, DataType::IntervalDs { .. }) => days,
                (DataType::IntervalYm { .. }, DataType::IntervalYm { .. }) => months,
                // Refused when the operands' types are checked.
                _ => return Err((left, right)),
            };
            let op = if *op == BinaryOperator::Plus {
                trixdb_ir::BinaryOp::Plus
            } else {
                trixdb_ir::BinaryOp::Minus
            };
            Ok(BoundExpr::cast(
                BoundExpr::binary(left, op, right),
                data_type,
            ))
        }
        BinaryOperator::Multiply if interval(&left) && days(&right) => {
            Ok(scaled(left, right, false))
        }
        BinaryOperator::Multiply if days(&left) && interval(&right) => {
            Ok(scaled(right, left, false))
        }
        BinaryOperator::Divide if interval(&left) && days(&right) => Ok(scaled(left, right, true)),
        BinaryOperator::Plus if temporal(&left) && days(&right) => {
            Ok(moved(ScalarFunc::DateAddDays, vec![left, right]))
        }
        BinaryOperator::Plus if days(&left) && temporal(&right) => {
            Ok(moved(ScalarFunc::DateAddDays, vec![right, left]))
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
            Ok(moved(ScalarFunc::DateSubDays, vec![left, right]))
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
            func: ScalarFunc::Oracle(OracleFunc::ToTimestamp | OracleFunc::ToTimestampTz),
            ..
        }
    )
}

/// `INTERVAL 'text' first [TO last]` with its declared digits.
fn interval_expression(interval: &Interval) -> Result<BoundExpr, DbError> {
    let field = |field: &DateTimeField| {
        Ok(match field {
            DateTimeField::Year => IntervalField::Year,
            DateTimeField::Month => IntervalField::Month,
            DateTimeField::Day => IntervalField::Day,
            DateTimeField::Hour => IntervalField::Hour,
            DateTimeField::Minute => IntervalField::Minute,
            DateTimeField::Second => IntervalField::Second,
            other => {
                return Err(DbError::Syntax(format!("`{other}` is no interval field")));
            }
        })
    };
    let text = match interval.value.as_ref() {
        Expr::Value(value) => value.value.clone().into_string(),
        _ => None,
    }
    .ok_or_else(|| DbError::Syntax("INTERVAL takes a string literal".into()))?;
    let first = field(
        interval
            .leading_field
            .as_ref()
            .ok_or_else(|| DbError::Syntax("INTERVAL needs a field".into()))?,
    )?;
    let last = interval.last_field.as_ref().map_or(Ok(first), field)?;
    let value = interval_literal(&text, first, last)?;
    let digits = |precision: Option<u64>, default: u8| {
        precision.map_or(Ok(default), |precision| {
            u8::try_from(precision)
                .ok()
                .filter(|precision| *precision <= 9)
                .ok_or_else(raise::datetime_precision_out_of_range)
        })
    };
    let lead = digits(interval.leading_precision, 2)?;
    // The declared digits bound the leading field as it is written.
    let written = text.trim().trim_start_matches(['+', '-']);
    let leading = written
        .split([' ', ':', '-', '.'])
        .next()
        .unwrap_or_default()
        .trim_start_matches('0');
    if leading.len() > usize::from(lead) {
        return Err(DbError::OutOfRange {
            domain: trixdb_core::RangeDomain::IntervalLeading {
                precision: Some(lead),
            },
            column: None,
        });
    }
    let data_type = match value {
        Value::IntervalYm(_) => DataType::IntervalYm { precision: lead },
        _ => DataType::IntervalDs {
            day_precision: if first == IntervalField::Day { lead } else { 2 },
            fraction_precision: digits(interval.fractional_seconds_precision, 6)?,
        },
    };
    Ok(BoundExpr::cast(BoundExpr::literal(value), data_type))
}

/// `EXTRACT(field FROM value)`: the field has to belong to the value's type.
fn extract(field: &DateTimeField, value: BoundExpr) -> Result<BoundExpr, DbError> {
    let name = field.to_string().to_uppercase();
    let data_type = value.data_type();
    let plain = match name.as_str() {
        "YEAR" => ExtractField::Year,
        "MONTH" => ExtractField::Month,
        "DAY" => ExtractField::Day,
        "HOUR" => ExtractField::Hour,
        "MINUTE" => ExtractField::Minute,
        "SECOND" => ExtractField::Second,
        "TIMEZONE_HOUR" | "TIMEZONE_MINUTE" => {
            if !matches!(data_type, DataType::TimestampTz { .. }) {
                return Err(DbError::Function(FunctionFault::Datetime(
                    DatetimeFault::ExtractField,
                )));
            }
            let hour = name == "TIMEZONE_HOUR";
            return Ok(BoundExpr::scalar(
                ScalarFunc::Oracle(OracleFunc::ZoneField { hour }),
                vec![value],
            ));
        }
        _ => {
            return Err(DbError::Unsupported(format!("EXTRACT({name} FROM ...)")));
        }
    };
    let calendar = matches!(
        plain,
        ExtractField::Year | ExtractField::Month | ExtractField::Day
    );
    let belongs = match data_type {
        DataType::Date | DataType::DateOnly => calendar,
        DataType::IntervalYm { .. } => matches!(plain, ExtractField::Year | ExtractField::Month),
        DataType::IntervalDs { .. } => !matches!(plain, ExtractField::Year | ExtractField::Month),
        _ => true,
    };
    if !belongs {
        return Err(DbError::Function(FunctionFault::Datetime(
            DatetimeFault::ExtractField,
        )));
    }
    Ok(BoundExpr::scalar(ScalarFunc::Extract(plain), vec![value]))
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
        crate::dialect::oracle::SEMANTICS.nulls_first(desc)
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
            reverse_ties: false,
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

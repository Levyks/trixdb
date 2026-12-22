//! Binding of MySQL expressions: every operator and call is resolved to an
//! operation with the type MySQL gives its result.
//!
//! Comparisons whose operands already agree in type stay plain comparisons,
//! which the planner can turn into key lookups and hash joins; the others are
//! calls that convert as MySQL converts.

use crate::frontend::lower::{LowerHost, SessionValue, call_name};
use trixdb_core::{CharsetId, CollationId, DataType, DbError, Value};
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef, ScalarFunc};
use trixdb_ir::mysql::temporal::{self, Fields, Kind, Unit};
use trixdb_ir::mysql::{
    Call, Class, CompareMode, Context, Func, MatchMode, Settings, SqlModes, Ty,
    aggregate_collation, coercibility, common_mode, common_type, compare_mode, format_type,
    function, geometry_type, result_type,
};
use trixdb_ir::{BinaryOp, CompareOp, Scope, UnaryOp};
use trixdb_syntax::ast::{
    BinaryOperator, CaseWhen, DataType as AstDataType, DateTimeField, Expr, Function,
    FunctionArguments, Interval, JsonFallback, MatchMode as AstMatchMode, MySqlExpr, TemporalKind,
    TrimSide, UnaryOperator, Value as AstValue,
};

type Result<T> = std::result::Result<T, DbError>;

fn my(code: u16, message: impl Into<String>) -> DbError {
    DbError::Mysql {
        code,
        message: message.into(),
    }
}

/// A call with its result type.
fn call(func: Func, ty: Ty, args: Vec<BoundExpr>) -> BoundExpr {
    BoundExpr::scalar(ScalarFunc::MySql(Call::new(func, ty)), args)
}

/// `expr` under the type `ty`, its value untouched.
fn typed(expr: BoundExpr, ty: Ty) -> BoundExpr {
    if Ty::of(expr.as_ref()) == ty {
        return expr;
    }
    call(Func::Typed, ty, vec![expr])
}

fn ty(expr: &BoundExpr) -> Ty {
    Ty::of(expr.as_ref())
}

/// The value of a constant, the type it was given aside.
fn constant(expr: &BoundExpr) -> Option<&Value> {
    fn value(expr: ExprRef<'_>) -> Option<&Value> {
        match expr.node() {
            ExprKind::Literal(value) => Some(value),
            ExprKind::Scalar {
                func: ScalarFunc::MySql(call),
                args,
            } if matches!(call.func, Func::Typed | Func::SystemVariable) => value(args.first()?),
            _ => None,
        }
    }
    value(expr.as_ref())
}

/// Whether the type of `expr` is only known once its value is.
fn is_open(expr: &BoundExpr) -> bool {
    matches!(
        expr.node(),
        ExprKind::BindSlot { .. }
            | ExprKind::ScalarSubquery { .. }
            | ExprKind::ScalarSubqueryEval { .. }
    )
}

fn is_constant(expr: &BoundExpr) -> bool {
    constant(expr).is_some() || matches!(expr.node(), ExprKind::BindSlot { .. })
}

/// `@name` and `@@name`. MySQL reads no other bare name as a session value.
pub fn identifier<H: LowerHost + ?Sized>(host: &mut H, name: &str) -> Result<Option<BoundExpr>> {
    if let Some(variable) = name.strip_prefix("@@") {
        return host.system_variable(variable).map(|value| {
            let literal = BoundExpr::literal(value);
            let expr = match constant(&literal) {
                Some(Value::Varchar(text)) => {
                    let len = text.chars().count() as u32;
                    typed(
                        literal,
                        Ty::text(len, CollationId::UTF8MB3_GENERAL_CI, coercibility::SYSTEM),
                    )
                }
                _ => literal,
            };
            let result = ty(&expr);
            Some(call(Func::SystemVariable, result, vec![expr]))
        });
    }
    let Some(variable) = name.strip_prefix('@').filter(|name| !name.starts_with('@')) else {
        return Ok(None);
    };
    Ok(Some(user_variable(host, variable)))
}

fn user_variable<H: LowerHost + ?Sized>(host: &mut H, name: &str) -> BoundExpr {
    let (_, known) = host.user_variables().get(name);
    // The type is the one the variable has now.
    host.mark_unreusable();
    let ty = match known.class {
        // An unset user variable has the binary type MySQL reports for it.
        Class::Null => Ty::binary(u32::MAX),
        _ => Ty {
            coercibility: coercibility::IMPLICIT,
            ..known
        },
    };
    let name = BoundExpr::literal(Value::Varchar(name.to_lowercase()));
    call(Func::Variable, ty, vec![name])
}

/// The MySQL forms of `expr`; `None` leaves it to the shared binder, which
/// resolves names and runs subqueries.
pub fn expression<H: LowerHost + ?Sized>(
    host: &mut H,
    expr: &Expr,
    scope: &Scope,
) -> Result<Option<BoundExpr>> {
    if let Expr::CompoundIdentifier(parts) = expr
        && let Some(first) = parts.first()
        && first.quote_style.is_none()
    {
        if let Some(rest) = first.value.strip_prefix("@@") {
            let mut name = format!("@@{rest}");
            for part in &parts[1..] {
                name.push('.');
                name.push_str(&part.value);
            }
            return identifier(host, &name);
        }
        if let Some(rest) = first
            .value
            .strip_prefix('@')
            .filter(|name| !name.starts_with('@'))
        {
            let mut name = format!("@{rest}");
            for part in &parts[1..] {
                name.push('.');
                name.push_str(&part.value);
            }
            return identifier(host, &name);
        }
    }
    Binder { host, scope }.lower(expr)
}

/// A condition as the engine tests it: numbers and truth values as they are,
/// anything else converted.
pub fn condition(expr: BoundExpr) -> BoundExpr {
    let of = ty(&expr);
    let plain = matches!(
        of.class,
        Class::Int | Class::Year | Class::Decimal | Class::Float | Class::Double | Class::Bit
    ) && !is_open(&expr);
    if plain || of.class == Class::Null && constant(&expr).is_some() {
        expr
    } else {
        call(Func::Truth, Ty::BOOL, vec![expr])
    }
}

struct Binder<'a, H: ?Sized> {
    host: &'a mut H,
    scope: &'a Scope,
}

impl<H: LowerHost + ?Sized> Binder<'_, H> {
    fn bind(&mut self, expr: &Expr) -> Result<BoundExpr> {
        self.host.bind(expr, self.scope)
    }

    fn all(&mut self, exprs: &[Expr]) -> Result<Vec<BoundExpr>> {
        exprs.iter().map(|expr| self.bind(expr)).collect()
    }

    fn settings(&self) -> &Settings {
        self.host.mysql()
    }

    fn connection(&self) -> CollationId {
        self.settings().connection_collation
    }

    fn context(&self) -> Context {
        let settings = self.settings();
        Context {
            connection: settings.connection_collation,
            no_unsigned_subtraction: settings.modes.has(SqlModes::NO_UNSIGNED_SUBTRACTION),
            div_precision_increment: settings.div_precision_increment,
        }
    }

    /// Resolve `func` called `name` over bound arguments.
    fn resolved(&self, func: Func, name: &str, args: Vec<BoundExpr>) -> Result<BoundExpr> {
        let types: Vec<Ty> = args.iter().map(ty).collect();
        let integer = |at: usize| match constant(args.get(at)?)? {
            Value::Int64(value) => Some(*value),
            Value::Bool(flag) => Some(i64::from(*flag)),
            Value::Decimal(value) => value
                .round_to_scale(0, trixdb_core::RoundingStrategy::MidpointAwayFromZero)?
                .to_i64(),
            _ => None,
        };
        let result = match func {
            Func::Geo(geo) => geometry_type(geo, args.len()),
            Func::UnixTimestamp if args.len() == 1 => match constant(&args[0]) {
                Some(Value::Varchar(text)) => {
                    let decimals = text
                        .rsplit_once('.')
                        .and_then(|(_, fraction)| {
                            let digits: String =
                                fraction.chars().take_while(char::is_ascii_digit).collect();
                            (!digits.is_empty()).then(|| digits.len().min(6) as u8)
                        })
                        .unwrap_or(0);
                    if decimals == 0 {
                        Ty::INT
                    } else {
                        Ty::decimal(11 + u32::from(decimals), decimals)
                    }
                }
                _ => result_type(func, name, &types, &integer, &self.context())?,
            },
            _ => result_type(func, name, &types, &integer, &self.context())?,
        };
        Ok(call(func, result, args))
    }

    /// A text literal in the connection's character set.
    fn text(&self, value: &str) -> BoundExpr {
        self.text_in(value, self.connection())
    }

    fn text_in(&self, value: &str, collation: CollationId) -> BoundExpr {
        typed(
            BoundExpr::literal(Value::Varchar(value.to_string())),
            Ty::text(
                value.chars().count() as u32,
                collation,
                coercibility::LITERAL,
            ),
        )
    }

    fn lower(&mut self, expr: &Expr) -> Result<Option<BoundExpr>> {
        Ok(Some(match expr {
            Expr::Value(value) => return self.literal(value),
            Expr::Nested(inner) => self.bind(inner)?,
            Expr::UnaryOp { op, expr } => self.unary(*op, expr)?,
            Expr::BinaryOp { left, op, right } => return self.binary(left, op, right).map(Some),
            Expr::Function(function) => return self.function(function),
            Expr::IsNull(inner) => BoundExpr::is_null(self.bind(inner)?, false),
            Expr::IsNotNull(inner) => BoundExpr::is_null(self.bind(inner)?, true),
            Expr::IsTrue(inner) => BoundExpr::is_bool(self.truth(inner)?, true, false),
            Expr::IsNotTrue(inner) => BoundExpr::is_bool(self.truth(inner)?, true, true),
            Expr::IsFalse(inner) => BoundExpr::is_bool(self.truth(inner)?, false, false),
            Expr::IsNotFalse(inner) => BoundExpr::is_bool(self.truth(inner)?, false, true),
            Expr::IsUnknown(inner) => BoundExpr::is_null(self.truth(inner)?, false),
            Expr::IsNotUnknown(inner) => BoundExpr::is_null(self.truth(inner)?, true),
            Expr::Between {
                expr,
                negated,
                low,
                high,
            } => self.between(expr, *negated, low, high)?,
            Expr::InList {
                expr,
                list,
                negated,
            } => self.in_list(expr, list, *negated)?,
            Expr::Like {
                negated,
                expr,
                pattern,
                escape,
                ..
            } => {
                let escape = match escape.as_deref() {
                    Some(Expr::Value(AstValue::String(text) | AstValue::National(text))) => {
                        Some(text.as_str())
                    }
                    Some(_) => return Err(my(1210, "Incorrect arguments to ESCAPE")),
                    None => None,
                };
                self.like(expr, pattern, escape, *negated)?
            }
            Expr::RLike {
                negated,
                expr,
                pattern,
                ..
            } => {
                let args = vec![self.bind(expr)?, self.bind(pattern)?];
                self.regexp_like(args, *negated)?
            }
            Expr::Cast { array: true, .. } => {
                return Err(my(
                    3905,
                    "CAST( .. AS .. ARRAY) is not supported outside of functional index definition",
                ));
            }
            Expr::Cast {
                expr, data_type, ..
            } => {
                let inner = self.bind(expr)?;
                self.cast(inner, data_type)?
            }
            Expr::Case {
                operand,
                conditions,
                else_result,
                ..
            } => self.case(operand.as_deref(), conditions, else_result.as_deref())?,
            Expr::Collate { expr, collation } => {
                let inner = self.bind(expr)?;
                self.collate(inner, &collation.last().value)?
            }
            Expr::Trim { side, what, expr } => {
                let func = match side {
                    Some(TrimSide::Leading) => Func::TrimLeading,
                    Some(TrimSide::Trailing) => Func::TrimTrailing,
                    None | Some(TrimSide::Both) => Func::Trim,
                };
                let mut args = vec![self.bind(expr)?];
                if let Some(what) = what {
                    args.push(self.bind(what)?);
                }
                self.resolved(func, "trim", args)?
            }
            Expr::Position { expr, r#in } => {
                let args = vec![self.bind(expr)?, self.bind(r#in)?];
                self.resolved(Func::Locate, "locate", args)?
            }
            Expr::Extract { field, expr } => {
                let args = vec![self.bind(expr)?];
                self.resolved(Func::Extract(unit(field)?), "extract", args)?
            }
            Expr::AtTimeZone {
                timestamp,
                time_zone,
            } => {
                let instant = self.bind(timestamp)?;
                let system = || BoundExpr::literal(Value::Varchar("SYSTEM".into()));
                let zone = match time_zone {
                    Some(zone) => self.bind(zone)?,
                    None => system(),
                };
                self.resolved(Func::ConvertTz, "convert_tz", vec![instant, system(), zone])?
            }
            Expr::TypedString { kind, value } => {
                let text = value
                    .as_string()
                    .ok_or_else(|| DbError::Syntax("a typed literal holds a string".into()))?;
                self.temporal_literal(*kind, text)?
            }
            Expr::MySql(form) => self.form(form)?,
            Expr::Tuple(_) => return Err(my(1241, "Operand should contain 1 column(s)")),
            Expr::Interval(_) => {
                return Err(DbError::Syntax(
                    "an INTERVAL stands beside a date only".into(),
                ));
            }
            _ => return Ok(None),
        }))
    }

    fn literal(&mut self, value: &AstValue) -> Result<Option<BoundExpr>> {
        Ok(Some(match value {
            AstValue::Number(text) => number(text)?,
            AstValue::String(text) => self.text(text),
            AstValue::National(text) => self.text_in(text, CollationId::UTF8MB3_GENERAL_CI),
            AstValue::Hex(digits) => bytes_literal(hex(digits)?),
            AstValue::Bits(digits) => bytes_literal(bits(digits)?),
            AstValue::Boolean(flag) => BoundExpr::literal(Value::Bool(*flag)),
            AstValue::Null => BoundExpr::literal(Value::Null),
            AstValue::Bind(_) => return Ok(None),
        }))
    }

    fn temporal_literal(&self, kind: TemporalKind, text: &str) -> Result<BoundExpr> {
        let refused = |kind: &str| my(1525, format!("Incorrect {kind} value: '{text}'"));
        let modes = self.settings().modes;
        if kind == TemporalKind::Time {
            let parsed = temporal::parse_time(text)
                .filter(|parsed| {
                    !parsed.truncated && parsed.fields.to_time().abs() <= temporal::MAX_TIME
                })
                .ok_or_else(|| refused("TIME"))?;
            return Ok(typed(
                BoundExpr::literal(Value::Time(parsed.fields.to_time())),
                Ty::time(parsed.decimals),
            ));
        }
        let shown = if kind == TemporalKind::Date {
            "DATE"
        } else {
            "DATETIME"
        };
        let parsed = temporal::parse_datetime(text).ok_or_else(|| refused(shown))?;
        let fields = parsed.fields;
        let zero = fields.is_zero_date();
        let possible = if zero {
            !modes.has(SqlModes::NO_ZERO_DATE)
        } else if fields.has_zero_part() {
            !modes.has(SqlModes::NO_ZERO_IN_DATE)
        } else {
            modes.has(SqlModes::ALLOW_INVALID_DATES)
                || fields.day <= temporal::days_in_month(fields.year, fields.month)
        };
        let is_date = fields.kind == Kind::Date;
        if !possible || parsed.truncated || kind == TemporalKind::Date && !is_date {
            return Err(refused(shown));
        }
        Ok(if kind == TemporalKind::Date {
            typed(BoundExpr::literal(fields.to_value()), Ty::DATE)
        } else if is_date {
            return Err(refused(shown));
        } else {
            typed(
                BoundExpr::literal(fields.to_value()),
                Ty::datetime(parsed.decimals),
            )
        })
    }

    fn unary(&mut self, op: UnaryOperator, expr: &Expr) -> Result<BoundExpr> {
        if op == UnaryOperator::Minus
            && let Expr::Value(AstValue::Number(text)) = expr
        {
            return number(&format!("-{text}"));
        }
        let inner = self.bind(expr)?;
        Ok(match op {
            UnaryOperator::Plus => inner,
            UnaryOperator::Minus => self.resolved(Func::Neg, "-", vec![inner])?,
            UnaryOperator::Not => BoundExpr::unary(UnaryOp::Not, condition(inner)),
            UnaryOperator::BitwiseNot => self.resolved(Func::BitNot, "~", vec![inner])?,
        })
    }

    fn truth(&mut self, expr: &Expr) -> Result<BoundExpr> {
        self.bind(expr).map(condition)
    }

    fn binary(&mut self, left: &Expr, op: &BinaryOperator, right: &Expr) -> Result<BoundExpr> {
        use BinaryOperator as Op;
        if let Some(compare) = comparison(op) {
            return self.compare(left, Some(compare), right);
        }
        let pipes = self.settings().modes.has(SqlModes::PIPES_AS_CONCAT);
        match op {
            Op::Spaceship => return self.compare(left, None, right),
            Op::Assignment => {
                let Some(name) = variable_name(left) else {
                    return Err(DbError::Syntax(
                        "only a user variable can be assigned".into(),
                    ));
                };
                let value = self.bind(right)?;
                let target = BoundExpr::literal(Value::Varchar(name.to_lowercase()));
                let ty = ty(&value);
                self.host.mark_unreusable();
                // The type later statements read the variable with.
                self.host.user_variables().declare(&name, ty);
                return Ok(call(Func::AssignVariable, ty, vec![target, value]));
            }
            Op::And | Op::Or | Op::Xor => {}
            Op::Plus | Op::Minus => {
                if let Expr::Interval(interval) = right {
                    return self.date_add(left, interval, *op == Op::Minus);
                }
                if let (Expr::Interval(interval), Op::Plus) = (left, op) {
                    return self.date_add(right, interval, false);
                }
            }
            _ => {}
        }
        let logical = match op {
            Op::And => Some(BinaryOp::And),
            Op::Or => Some(BinaryOp::Or),
            // In default MySQL mode `||` is a synonym for logical OR;
            // PIPES_AS_CONCAT keeps it as string concatenation below.
            Op::StringConcat if !pipes => Some(BinaryOp::Or),
            _ => None,
        };
        if let Some(logical) = logical {
            let (a, b) = (self.truth(left)?, self.truth(right)?);
            return Ok(BoundExpr::binary(a, logical, b));
        }
        let args = vec![self.bind(left)?, self.bind(right)?];
        let func = match op {
            Op::Plus => Func::Add,
            Op::Minus => Func::Sub,
            Op::Multiply => Func::Mul,
            Op::Divide => Func::Div,
            Op::IntegerDivide => Func::IntDiv,
            Op::Modulo => Func::Mod,
            Op::BitwiseAnd => Func::BitAnd,
            Op::BitwiseOr => Func::BitOr,
            Op::BitwiseXor => Func::BitXor,
            Op::ShiftLeft => Func::ShiftLeft,
            Op::ShiftRight => Func::ShiftRight,
            Op::Xor => Func::Xor,
            Op::StringConcat => Func::Concat,
            Op::Arrow | Op::LongArrow => {
                let extracted = self.resolved(Func::JsonExtract, "json_extract", args)?;
                return if *op == Op::LongArrow {
                    self.resolved(Func::JsonUnquote, "json_unquote", vec![extracted])
                } else {
                    Ok(extracted)
                };
            }
            other => {
                return Err(DbError::Syntax(format!("`{other}` is no MySQL operator")));
            }
        };
        let name = if func == Func::Concat {
            "concat".to_string()
        } else {
            op.to_string()
        };
        self.resolved(func, &name, args)
    }

    /// Compare two operands, rows among them; `None` is `<=>`.
    fn compare(&mut self, left: &Expr, op: Option<CompareOp>, right: &Expr) -> Result<BoundExpr> {
        let (left, right) = (unnested(left), unnested(right));
        if let (Expr::Tuple(a), Expr::Tuple(b)) = (left, right) {
            if a.len() != b.len() {
                return Err(my(
                    1241,
                    format!("Operand should contain {} column(s)", a.len()),
                ));
            }
            return self.compare_rows(a, op, b);
        }
        for (side, other) in [(left, right), (right, left)] {
            if let Expr::Tuple(items) = side
                && !matches!(other, Expr::Subquery(_))
            {
                return Err(my(
                    1241,
                    format!("Operand should contain {} column(s)", items.len()),
                ));
            }
        }
        let (a, b) = (self.bind(left)?, self.bind(right)?);
        self.compare_bound(a, op, b)
    }

    /// Rows compare column by column, the first difference deciding.
    fn compare_rows(&mut self, a: &[Expr], op: Option<CompareOp>, b: &[Expr]) -> Result<BoundExpr> {
        let pairs = a.iter().zip(b);
        let join = |parts: Vec<BoundExpr>, by: BinaryOp| {
            parts
                .into_iter()
                .reduce(|left, right| BoundExpr::binary(left, by, right))
                .ok_or_else(|| DbError::Syntax("an empty row".into()))
        };
        match op {
            None | Some(CompareOp::Eq) => {
                let parts = pairs
                    .map(|(x, y)| self.compare(x, op, y))
                    .collect::<Result<_>>()?;
                join(parts, BinaryOp::And)
            }
            Some(CompareOp::NotEq) => {
                let parts = pairs
                    .map(|(x, y)| self.compare(x, op, y))
                    .collect::<Result<_>>()?;
                join(parts, BinaryOp::Or)
            }
            Some(op) => {
                let strict = match op {
                    CompareOp::Lt | CompareOp::LtEq => CompareOp::Lt,
                    _ => CompareOp::Gt,
                };
                let last = a.len() - 1;
                let mut result = self.compare(&a[last], Some(op), &b[last])?;
                for at in (0..last).rev() {
                    let before = self.compare(&a[at], Some(strict), &b[at])?;
                    let same = self.compare(&a[at], Some(CompareOp::Eq), &b[at])?;
                    result = BoundExpr::binary(
                        before,
                        BinaryOp::Or,
                        BoundExpr::binary(same, BinaryOp::And, result),
                    );
                }
                Ok(result)
            }
        }
    }

    fn compare_bound(
        &mut self,
        a: BoundExpr,
        op: Option<CompareOp>,
        b: BoundExpr,
    ) -> Result<BoundExpr> {
        let name = op.map_or("<=>", |op| match op {
            CompareOp::Eq => "=",
            CompareOp::NotEq => "<>",
            CompareOp::Lt => "<",
            CompareOp::LtEq => "<=",
            CompareOp::Gt => ">",
            CompareOp::GtEq => ">=",
        });
        let (mut a, mut b) = (a, b);
        if let Some(op) = op
            && self.align(name, &mut a, &mut b)?
        {
            return Ok(BoundExpr::binary(a, op.binary(), b));
        }
        let mode = self.mode(name, &a, &b)?;
        Ok(match op {
            Some(op) => call(Func::Compare(op, mode), Ty::BOOL, vec![a, b]),
            None => call(Func::NullSafeEqual(mode), Ty::BOOL, vec![a, b]),
        })
    }

    fn mode(&self, name: &str, a: &BoundExpr, b: &BoundExpr) -> Result<CompareMode> {
        if is_open(a) || is_open(b) {
            return Ok(CompareMode::Dynamic);
        }
        compare_mode(
            name,
            &ty(a),
            &ty(b),
            (is_constant(a), is_constant(b)),
            self.connection(),
        )
    }

    /// Bring two operands to values that compare as they are. `false` leaves
    /// them for a comparison that converts each time.
    fn align(&mut self, name: &str, a: &mut BoundExpr, b: &mut BoundExpr) -> Result<bool> {
        if self.align_constant(name, a, b)? || self.align_constant(name, b, a)? {
            return Ok(true);
        }
        if let Some(aligned) = self.align_typed_slot(name, a, b)? {
            return Ok(aligned);
        }
        if let Some(aligned) = self.align_typed_slot(name, b, a)? {
            return Ok(aligned);
        }
        let (x, y) = (ty(a), ty(b));
        // A parameter beside a column is read as a value of the column.
        for swapped in [false, true] {
            let (column, slot) = if swapped {
                (&*b, &mut *a)
            } else {
                (&*a, &mut *b)
            };
            if matches!(
                column.node(),
                ExprKind::Column { .. } | ExprKind::Outer { .. }
            ) && matches!(slot.node(), ExprKind::BindSlot { .. })
                && !matches!(
                    ty(column).class,
                    Class::Enum | Class::Set | Class::Json | Class::Geometry | Class::Bit
                )
            {
                let wanted = column.data_type();
                if let Some(data_type) = slot.bind_slot_type_mut() {
                    *data_type = wanted;
                }
                return Ok(true);
            }
        }
        if is_open(a) || is_open(b) {
            return Ok(false);
        }
        let exact = |expr: &BoundExpr, ty: &Ty| {
            matches!(ty.class, Class::Int | Class::Year | Class::Decimal)
                && !yields_truth(expr.as_ref())
        };
        if exact(a, &x) && exact(b, &y) {
            return Ok(true);
        }
        let same = x.class == y.class;
        Ok(match x.class {
            Class::Double | Class::Float => same || exact(b, &y) && constant(b).is_some(),
            Class::Date | Class::DateTime => {
                matches!(y.class, Class::Date | Class::DateTime)
                    && a.data_type().is_temporal()
                    && b.data_type().is_temporal()
            }
            Class::Time => same,
            // Text without a collation of its own orders by code points.
            Class::Str
                if [&*a, &*b]
                    .iter()
                    .any(|side| matches!(side.data_type(), DataType::Varchar { .. })) =>
            {
                false
            }
            Class::Str if same => {
                if x.is_binary_text() || y.is_binary_text() {
                    return Ok(x.is_binary_text() && y.is_binary_text());
                }
                let (collation, _) = aggregate_collation(name, &[x, y], self.connection(), true)?;
                x.collation == collation && y.collation == collation
            }
            _ => false,
        })
    }

    /// Rewrite the constant `side` as a value of the type of `column`.
    /// `align_constant` for a parameter of a plan compiled for one set of
    /// bind types, which has the type of its value but not the value. Where
    /// that alignment keeps every value of the type as it is, the slot is
    /// compared bare, as its literal would be. Where it converts the value
    /// (two-digit years, numbers in quotes, text read as dates, booleans as
    /// integers), the plan is not reusable and each execution plans from its
    /// values. `None` when `side` is no such slot.
    fn align_typed_slot(
        &mut self,
        name: &str,
        column: &mut BoundExpr,
        side: &mut BoundExpr,
    ) -> Result<Option<bool>> {
        let Some(slot) = side.as_ref().typed_bind() else {
            return Ok(None);
        };
        let ExprKind::BindSlot {
            data_type: kind, ..
        } = slot.node()
        else {
            return Ok(None);
        };
        if constant(column).is_some() || is_open(column) || column.as_ref().typed_bind().is_some() {
            return Ok(None);
        }
        let (of, with) = (ty(column), ty(side));
        if with.class == Class::Null {
            *side = BoundExpr::literal(Value::Null);
            return Ok(Some(of.class != Class::Json));
        }
        let numeric = matches!(
            kind,
            DataType::Int64 | DataType::Decimal { .. } | DataType::Float64
        );
        let kept = !matches!(column.data_type(), DataType::Uuid)
            && match of.class {
                Class::Int | Class::Decimal => numeric && !yields_truth(column.as_ref()),
                Class::Double | Class::Float => {
                    numeric && (of.class == Class::Double || with.class != Class::Decimal)
                }
                Class::Date | Class::DateTime => {
                    column.data_type().is_temporal() && matches!(kind, DataType::Timestamp { .. })
                }
                Class::Time => matches!(kind, DataType::Time { .. }),
                Class::Str if of.is_binary_text() => matches!(kind, DataType::Bytes),
                Class::Str => {
                    matches!(kind, DataType::Varchar { .. })
                        && aggregate_collation(name, &[of, with], self.connection(), true)?.0
                            == of.collation
                }
                _ => false,
            };
        if !kept {
            self.host.mark_unreusable();
            return Ok(None);
        }
        *side = slot.to_expr();
        Ok(Some(true))
    }

    fn align_constant(
        &self,
        name: &str,
        column: &mut BoundExpr,
        side: &mut BoundExpr,
    ) -> Result<bool> {
        if constant(column).is_some() {
            return Ok(false);
        }
        let Some(value) = constant(side).cloned() else {
            return Ok(false);
        };
        let (of, with) = (ty(column), ty(side));
        if value.is_null() {
            // Nothing compares with NULL, whatever the other type.
            *side = BoundExpr::literal(Value::Null);
            return Ok(of.class != Class::Json);
        }
        let literal = match (of.class, &value) {
            (Class::Int | Class::Year | Class::Decimal, _) if yields_truth(column.as_ref()) => None,
            (Class::Year, Value::Int64(v)) => match *v {
                1..=69 => Some(Value::Int64(2000 + *v)),
                70..=99 => Some(Value::Int64(1900 + *v)),
                0 | 100..=2155 => Some(Value::Int64(*v)),
                _ => None,
            },
            (Class::Int | Class::Year | Class::Decimal, Value::Bool(flag)) => {
                Some(Value::Int64(i64::from(*flag)))
            }
            (
                Class::Int | Class::Year | Class::Decimal,
                Value::Int64(_) | Value::Decimal(_) | Value::Float64(_),
            ) => Some(value),
            (
                Class::Double | Class::Float,
                Value::Int64(_) | Value::Decimal(_) | Value::Float64(_),
            ) if of.class == Class::Double || with.class != Class::Decimal => Some(value),
            (Class::Int | Class::Decimal, Value::Varchar(text)) => {
                // A clean number in quotes means the number.
                let plain = !text.is_empty()
                    && text.len() <= 18
                    && text
                        .bytes()
                        .enumerate()
                        .all(|(at, b)| b.is_ascii_digit() || b == b'.' || at == 0 && b == b'-');
                plain
                    .then(|| trixdb_core::numeric::parse_exact_decimal(text).ok())
                    .flatten()
                    .map(trixdb_core::numeric::number_value)
            }
            (Class::Date | Class::DateTime, Value::Varchar(text))
                if column.data_type().is_temporal() =>
            {
                let kind = if of.class == Class::Date {
                    "DATE"
                } else {
                    "DATETIME"
                };
                let refused = || my(1525, format!("Incorrect {kind} value: '{text}'"));
                let parsed = temporal::parse_datetime(text).ok_or_else(refused)?;
                let fields = parsed.fields;
                if !fields.has_zero_part()
                    && fields.day > temporal::days_in_month(fields.year, fields.month)
                {
                    return Err(refused());
                }
                (!parsed.truncated && parsed.offset.is_none()).then(|| {
                    Value::Timestamp(
                        Fields {
                            kind: Kind::DateTime,
                            ..fields
                        }
                        .to_micros(),
                    )
                })
            }
            (Class::Date | Class::DateTime, Value::Timestamp(_))
                if column.data_type().is_temporal() =>
            {
                Some(value)
            }
            (Class::Time, Value::Varchar(text)) => temporal::parse_time(text)
                .filter(|parsed| !parsed.truncated)
                .map(|parsed| Value::Time(parsed.fields.to_time())),
            (Class::Time, Value::Time(_)) => Some(value),
            _ if matches!(column.data_type(), DataType::Uuid) => match &value {
                Value::Uuid(id) => Some(Value::Uuid(*id)),
                Value::Varchar(text) => trixdb_core::Uuid::try_parse(text)
                    .ok()
                    .map(|id| Value::Uuid(id.into_bytes())),
                Value::Bytes(bytes) => <[u8; 16]>::try_from(bytes.as_slice()).ok().map(Value::Uuid),
                _ => None,
            },
            (Class::Str, Value::Varchar(text)) => {
                if of.is_binary_text() {
                    Some(Value::Bytes(with.charset().encode(text).0))
                } else {
                    let (collation, _) =
                        aggregate_collation(name, &[of, with], self.connection(), true)?;
                    (collation == of.collation).then_some(value)
                }
            }
            (Class::Str, Value::Bytes(_)) if of.is_binary_text() => Some(value),
            (Class::Enum, Value::Varchar(text)) if matches!(name, "=" | "<>" | "in") => {
                let DataType::Enum { members } = column.data_type() else {
                    return Ok(false);
                };
                // A text that is no member equals none of them.
                Some(Value::Varchar(
                    members
                        .into_iter()
                        .find(|member| of.collation.compare(member, text).is_eq())
                        .unwrap_or_else(|| format!("{text}\u{0}")),
                ))
            }
            _ => None,
        };
        Ok(match literal {
            Some(value) => {
                *side = BoundExpr::literal(value);
                true
            }
            None => false,
        })
    }

    fn between(
        &mut self,
        expr: &Expr,
        negated: bool,
        low: &Expr,
        high: &Expr,
    ) -> Result<BoundExpr> {
        let (probe, low, high) = (self.bind(expr)?, self.bind(low)?, self.bind(high)?);
        let (mut p, mut l, mut h) = (probe.clone(), low.clone(), high.clone());
        if self.align("between", &mut p, &mut l)?
            && self.align("between", &mut p, &mut h)?
            && p == probe
        {
            return Ok(BoundExpr::between(p, negated, l, h));
        }
        let args = vec![probe, low, high];
        let mode = if args.iter().any(is_open) {
            CompareMode::Dynamic
        } else {
            let types: Vec<Ty> = args.iter().map(ty).collect();
            let constants: Vec<bool> = args.iter().map(is_constant).collect();
            common_mode("between", &types, &constants, self.connection())?
        };
        Ok(call(Func::Between { negated, mode }, Ty::BOOL, args))
    }

    fn in_list(&mut self, expr: &Expr, list: &[Expr], negated: bool) -> Result<BoundExpr> {
        if let Expr::Tuple(items) = unnested(expr) {
            let mut result: Option<BoundExpr> = None;
            for candidate in list {
                let Expr::Tuple(other) = unnested(candidate) else {
                    return Err(my(
                        1241,
                        format!("Operand should contain {} column(s)", items.len()),
                    ));
                };
                if other.len() != items.len() {
                    return Err(my(
                        1241,
                        format!("Operand should contain {} column(s)", items.len()),
                    ));
                }
                let same = self.compare_rows(items, Some(CompareOp::Eq), other)?;
                result = Some(match result {
                    Some(before) => BoundExpr::binary(before, BinaryOp::Or, same),
                    None => same,
                });
            }
            let result = result.ok_or_else(|| DbError::Syntax("an empty list".into()))?;
            return Ok(if negated {
                BoundExpr::unary(UnaryOp::Not, result)
            } else {
                result
            });
        }
        let probe = self.bind(expr)?;
        let items = self.all(list)?;
        let mut aligned = Vec::with_capacity(items.len());
        for item in &items {
            let (mut p, mut i) = (probe.clone(), item.clone());
            if !self.align("in", &mut p, &mut i)? || p != probe {
                break;
            }
            aligned.push(i);
        }
        if aligned.len() == items.len() {
            return Ok(BoundExpr::in_list(probe, aligned, negated));
        }
        let types: Vec<Ty> = std::iter::once(&probe).chain(&items).map(ty).collect();
        if types.iter().all(Ty::is_textual) {
            aggregate_collation("in", &types, self.connection(), true)?;
        }
        let mut args = vec![probe];
        args.extend(items);
        Ok(call(Func::In { negated }, Ty::BOOL, args))
    }

    fn like(
        &mut self,
        expr: &Expr,
        pattern: &Expr,
        escape: Option<&str>,
        negated: bool,
    ) -> Result<BoundExpr> {
        let (text, pattern) = (self.bind(expr)?, self.bind(pattern)?);
        let (collation, _) =
            aggregate_collation("like", &[ty(&text), ty(&pattern)], self.connection(), true)?;
        let default = !self.settings().modes.has(SqlModes::NO_BACKSLASH_ESCAPES);
        let escape = match escape {
            None => default.then_some('\\'),
            Some(given) => {
                let mut chars = given.chars();
                match (chars.next(), chars.next()) {
                    (first, None) => first,
                    _ => return Err(my(1210, "Incorrect arguments to ESCAPE")),
                }
            }
        };
        Ok(call(
            Func::Like {
                negated,
                escape,
                collation,
            },
            Ty::BOOL,
            vec![text, pattern],
        ))
    }

    fn regexp_like(&mut self, args: Vec<BoundExpr>, negated: bool) -> Result<BoundExpr> {
        let types: Vec<Ty> = args.iter().take(2).map(ty).collect();
        if types.iter().any(Ty::is_binary_text)
            && types
                .iter()
                .any(|ty| ty.is_textual() && !ty.is_binary_text())
        {
            return Err(my(
                3995,
                format!(
                    "Character set '{}' cannot be used in conjunction with '{}' in call to regexp_like.",
                    types[1].collation.name(),
                    types[0].collation.name()
                ),
            ));
        }
        aggregate_collation("regexp", &types, self.connection(), true)?;
        Ok(call(Func::RegexpLike(negated), Ty::BOOL, args))
    }

    /// `CASE`, as tests tried in order whose results share a type.
    fn case(
        &mut self,
        operand: Option<&Expr>,
        arms: &[CaseWhen],
        otherwise: Option<&Expr>,
    ) -> Result<BoundExpr> {
        let mut tests = Vec::with_capacity(arms.len());
        let mut results = Vec::with_capacity(arms.len() + 1);
        for arm in arms {
            tests.push(match operand {
                Some(operand) => self.compare(operand, Some(CompareOp::Eq), &arm.condition)?,
                None => self.truth(&arm.condition)?,
            });
            results.push(self.bind(&arm.result)?);
        }
        if let Some(otherwise) = otherwise {
            results.push(self.bind(otherwise)?);
        }
        let types: Vec<Ty> = results.iter().map(ty).collect();
        let common = common_type(&types, self.connection(), "case")?;
        let mut results = results.into_iter().map(|result| branch(result, common));
        let arms: Vec<(BoundExpr, BoundExpr)> = tests.into_iter().zip(results.by_ref()).collect();
        Ok(typed(
            BoundExpr::case(None, arms, results.next().map(Box::new)),
            common,
        ))
    }

    fn collate(&mut self, expr: BoundExpr, name: &str) -> Result<BoundExpr> {
        let collation = collation_named(name)?;
        let of = ty(&expr);
        // Numbers become text of the connection's character set.
        let charset = if of.is_textual() || of.class == Class::Json {
            of.charset()
        } else {
            self.connection().charset()
        };
        if charset != collation.charset() {
            return Err(my(
                1253,
                format!(
                    "COLLATION '{}' is not valid for CHARACTER SET '{}'",
                    collation.name(),
                    charset.name()
                ),
            ));
        }
        let target = Ty {
            collation,
            coercibility: coercibility::EXPLICIT,
            ..Ty::text(of.len, collation, coercibility::EXPLICIT)
        };
        Ok(if of.class == Class::Str {
            typed(expr, target)
        } else {
            call(Func::ConvertUsing, target, vec![expr])
        })
    }

    fn cast(&mut self, expr: BoundExpr, data_type: &AstDataType) -> Result<BoundExpr> {
        if *data_type == AstDataType::Uuid {
            if self.host.strict_vendor() {
                return Err(DbError::Unsupported(
                    "UUID requires TrixDB extensions".into(),
                ));
            }
            return Ok(BoundExpr::cast(expr, DataType::Uuid));
        }
        let from = ty(&expr);
        let target = self.cast_target(&from, data_type)?;
        // `JSON_VALUE(... RETURNING type)` converts itself.
        if let ExprKind::Scalar {
            func: ScalarFunc::MySql(inner),
            args,
        } = expr.node()
            && inner.func == Func::JsonValue
        {
            return Ok(call(Func::JsonValue, target, args.to_vec()));
        }
        if target.class == Class::Json {
            return Ok(call(Func::CastJson, Ty::JSON, vec![expr]));
        }
        if target.class == Class::Geometry {
            return Ok(call(Func::Typed, target, vec![expr]));
        }
        // `CAST(x AS BINARY)` without a length keeps the bytes.
        if target.is_binary_text() && from.is_binary_text() && target.len == u32::MAX {
            return Ok(typed(
                expr,
                Ty {
                    len: from.len,
                    ..target
                },
            ));
        }
        Ok(call(Func::Cast, target, vec![expr]))
    }

    /// The type `CAST` gives for a written type.
    fn cast_target(&self, from: &Ty, data_type: &AstDataType) -> Result<Ty> {
        let fraction = |precision: Option<u64>| -> Result<u8> {
            match precision.unwrap_or(0) {
                digits @ 0..=6 => Ok(digits as u8),
                digits => Err(my(
                    1426,
                    format!("Too-big precision {digits} specified for 'CAST'. Maximum is 6."),
                )),
            }
        };
        let text = |collation: CollationId, len: Option<u32>| {
            Ty::text(len.unwrap_or(from.len), collation, coercibility::IMPLICIT)
        };
        // Without a length nothing is cut.
        let cut = |length: Option<u64>| -> Result<u32> {
            length.map_or(Ok(u32::MAX), |length| {
                u32::try_from(length)
                    .map_err(|_| DbError::Syntax(format!("`{length}` is no length")))
            })
        };
        let char_in = |collation: CollationId, length: Option<u64>| -> Result<Ty> {
            Ok(if collation == CollationId::BINARY {
                Ty::binary(cut(length)?)
            } else {
                text(collation, Some(cut(length)?))
            })
        };
        Ok(match data_type {
            AstDataType::Whole { unsigned: false } => Ty::INT,
            AstDataType::Whole { unsigned: true } => Ty::UINT,
            AstDataType::Decimal(info) => {
                let digits = info.precision.filter(|digits| *digits != 0).unwrap_or(10);
                let scale = info.scale.unwrap_or(0);
                if scale > 30 {
                    return Err(my(
                        1425,
                        format!(
                            "Too big scale {scale} specified for column 'cast'. Maximum is 30."
                        ),
                    ));
                }
                if digits > 65 {
                    return Err(my(
                        1426,
                        format!("Too-big precision {digits} specified for 'cast'. Maximum is 65."),
                    ));
                }
                if scale < 0 || scale as u64 > digits {
                    return Err(my(
                        1427,
                        "For float(M,D), double(M,D) or decimal(M,D), M must be >= D (column 'cast').",
                    ));
                }
                Ty::decimal(digits as u32, scale as u8)
            }
            AstDataType::Float(info) => match info.precision {
                Some(digits) if digits > 53 => {
                    return Err(my(
                        1426,
                        format!("Too-big precision {digits} specified for 'CAST'. Maximum is 53."),
                    ));
                }
                Some(digits) if digits > 24 => Ty::DOUBLE,
                _ => Ty {
                    class: Class::Float,
                    ..Ty::DOUBLE
                },
            },
            AstDataType::Real { .. } if self.settings().modes.has(SqlModes::REAL_AS_FLOAT) => Ty {
                class: Class::Float,
                ..Ty::DOUBLE
            },
            AstDataType::Real { .. } | AstDataType::Double(_) => Ty::DOUBLE,
            AstDataType::Date => Ty::DATE,
            AstDataType::Datetime(precision) => Ty::datetime(fraction(*precision)?),
            AstDataType::Time(precision) => Ty::time(fraction(*precision)?),
            AstDataType::Json => Ty::JSON,
            AstDataType::Year(_) => Ty {
                class: Class::Year,
                unsigned: true,
                ..Ty::int(4)
            },
            AstDataType::Binary(length) => Ty::binary(cut(*length)?),
            AstDataType::Char(length) => char_in(self.connection(), length.length)?,
            AstDataType::Nchar(length) => {
                char_in(CharsetId::UTF8MB3.default_collation(), length.length)?
            }
            AstDataType::CharIn { length, charset } => {
                char_in(charset_named(charset)?.default_collation(), *length)?
            }
            AstDataType::Custom(custom)
                if matches!(
                    custom.0.last().value.to_ascii_uppercase().as_str(),
                    "POINT"
                        | "LINESTRING"
                        | "POLYGON"
                        | "MULTIPOINT"
                        | "MULTILINESTRING"
                        | "MULTIPOLYGON"
                        | "GEOMETRYCOLLECTION"
                ) =>
            {
                Ty::GEOMETRY
            }
            other => {
                return Err(DbError::Syntax(format!("`{other}` is no type to cast to")));
            }
        })
    }

    fn date_add(&mut self, date: &Expr, interval: &Interval, negative: bool) -> Result<BoundExpr> {
        let Some(field) = &interval.leading_field else {
            return Err(DbError::Syntax("an INTERVAL needs its unit".into()));
        };
        let unit = unit(field)?;
        let args = vec![self.bind(date)?, self.bind(&interval.value)?];
        self.resolved(Func::DateAdd { unit, negative }, "date_add_interval", args)
    }

    /// The schema a call is looked for in.
    fn called_schema(&self, qualifier: Option<&str>) -> String {
        qualifier
            .or_else(|| self.host.selected_schema())
            .unwrap_or_else(|| self.host.schema_name())
            .to_string()
    }

    fn function(&mut self, function: &Function) -> Result<Option<BoundExpr>> {
        let (qualifier, name) = call_name(function);
        // A quoted name is an ordinary function identifier; `INTERVAL` is a
        // reserved word in this position and MySQL reports the name-parsing
        // diagnostic instead of resolving the native function.
        let called = function.name.last();
        if name == "INTERVAL" && called.quote_style.is_some() {
            let schema = self.called_schema(qualifier);
            return Err(my(
                1630,
                format!(
                    "FUNCTION {schema}.{} does not exist. Check the 'Function Name Parsing and \
                     Resolution' section in the Reference Manual",
                    called.value
                ),
            ));
        }
        if function.over.is_some() || crate::dialect::mysql::aggregates::is_aggregate(&name) {
            return Ok(None);
        }
        let args = arguments(function);
        let written = match &function.args {
            FunctionArguments::List(list) => list.args.len(),
            FunctionArguments::Subquery(_) => 1,
            FunctionArguments::None => 0,
        };
        if qualifier.is_none() && name == "GROUPING" {
            if written == 0 || written != args.len() {
                return Err(my(
                    1582,
                    "Incorrect parameter count in the call to native function 'GROUPING'",
                ));
            }
            if written > 64 {
                return Err(my(1210, "Incorrect arguments to GROUPING function"));
            }
            let bound = args
                .iter()
                .map(|arg| self.bind(arg))
                .collect::<Result<Vec<_>>>()?;
            if bound
                .iter()
                .any(|arg| matches!(arg.node(), ExprKind::Literal(Value::Int64(_))))
            {
                return Err(my(1210, "Incorrect arguments to GROUPING function"));
            }
            if !self.host.grouping_is_rollup() {
                return Err(my(1111, "Invalid use of group function"));
            }
            let mut indices = Vec::with_capacity(bound.len());
            for (position, argument) in bound.iter().enumerate() {
                let Some(index) = self.host.grouping_index(argument) else {
                    return Err(my(
                        3580,
                        format!(
                            "Argument #{} of GROUPING function is not in GROUP BY",
                            position + 1
                        ),
                    ));
                };
                indices.push(index);
            }
            let marker = indices
                .into_iter()
                .map(|index| BoundExpr::literal(Value::Int64(index as i64)))
                .collect();
            return Ok(Some(BoundExpr::scalar(ScalarFunc::Grouping, marker)));
        }
        if let Some(result) = self.session_call(&name, &args)? {
            return Ok(Some(result));
        }
        if qualifier.is_none()
            && matches!(
                name.as_str(),
                "UUID_V4" | "UUID_V7" | "UUID_V7_MIN" | "UUID_V7_MAX"
            )
        {
            if self.host.strict_vendor() {
                return Err(DbError::Unsupported(format!(
                    "unsupported scalar function `{name}`"
                )));
            }
            let (func, arity) = match name.as_str() {
                "UUID_V4" => (ScalarFunc::UuidV4, 0),
                "UUID_V7" => (ScalarFunc::UuidV7, 0),
                "UUID_V7_MIN" => (ScalarFunc::UuidV7Min, 1),
                _ => (ScalarFunc::UuidV7Max, 1),
            };
            if written != arity {
                return Err(DbError::TypeMismatch(format!(
                    "wrong number of arguments to `{name}`"
                )));
            }
            let bound = args
                .iter()
                .map(|arg| self.bind(arg))
                .collect::<Result<Vec<_>>>()?;
            return Ok(Some(BoundExpr::scalar(func, bound)));
        }
        let wrong_count = || {
            my(
                1582,
                format!("Incorrect parameter count in the call to native function '{name}'"),
            )
        };
        let Some(signature) = function_of(&name).filter(|_| qualifier.is_none()) else {
            let schema = self.called_schema(qualifier);
            return Err(my(
                1305,
                format!("FUNCTION {schema}.{} does not exist", called.value),
            ));
        };
        if written != args.len() || !(signature.min..=signature.max).contains(&written) {
            return Err(wrong_count());
        }
        let bound = args
            .iter()
            .map(|arg| self.bind(arg))
            .collect::<Result<Vec<_>>>()?;
        self.builtin(signature.func, &name, bound).map(Some)
    }

    fn builtin(&mut self, func: Func, name: &str, args: Vec<BoundExpr>) -> Result<BoundExpr> {
        let types: Vec<Ty> = args.iter().map(ty).collect();
        let paired = |even: bool| {
            if args.len().is_multiple_of(2) == even {
                Ok(())
            } else {
                Err(my(
                    1582,
                    format!("Incorrect parameter count in the call to native function '{name}'"),
                ))
            }
        };
        let lower = name.to_ascii_lowercase();
        let func = match func {
            Func::JsonObject => {
                paired(true)?;
                func
            }
            Func::JsonSet
            | Func::JsonInsert
            | Func::JsonReplace
            | Func::JsonArrayAppend
            | Func::JsonArrayInsert => {
                paired(false)?;
                func
            }
            Func::JsonMergePreserve if name == "JSON_MERGE" => {
                let bound = self.resolved(func, name, args)?;
                let ExprKind::Scalar {
                    func: ScalarFunc::MySql(call),
                    args,
                } = bound.node()
                else {
                    return Ok(bound);
                };
                return Ok(BoundExpr::scalar(
                    ScalarFunc::MySql(call.flagged(true)),
                    args.to_vec(),
                ));
            }
            Func::UnixTimestamp if args.is_empty() => {
                return Ok(BoundExpr::scalar(
                    ScalarFunc::MySql(Call::new(func, Ty::INT).flagged(true)),
                    args,
                ));
            }
            Func::Greatest(_) | Func::Least(_) => {
                let mode = if args.iter().any(is_open) {
                    CompareMode::Dynamic
                } else {
                    let constants: Vec<bool> = args.iter().map(is_constant).collect();
                    common_mode(&lower, &types, &constants, self.connection())?
                };
                if matches!(func, Func::Greatest(_)) {
                    Func::Greatest(mode)
                } else {
                    Func::Least(mode)
                }
            }
            Func::NullIf(_) => Func::NullIf(self.mode("nullif", &args[0], &args[1])?),
            Func::Strcmp(_) => {
                let (collation, _) =
                    aggregate_collation("strcmp", &types, self.connection(), true)?;
                Func::Strcmp(collation)
            }
            Func::Locate if name == "INSTR" => func,
            Func::RegexpLike(_) => return self.regexp_like(args, false),
            Func::StrToDate => {
                let result = match constant(&args[1]) {
                    Some(Value::Varchar(format)) => format_type(format),
                    Some(Value::Null) => Ty::datetime(0),
                    _ => Ty::datetime(6),
                };
                return Ok(call(func, result, args));
            }
            Func::Match { .. } => func,
            other => other,
        };
        let mut result = self.resolved(func, &lower, args)?;
        // The decimals a constant shows are known though it is text.
        if matches!(func, Func::Time | Func::Timestamp | Func::SecToTime)
            && let ExprKind::Scalar {
                func: ScalarFunc::MySql(resolved),
                args,
            } = result.node()
            && let Some(Value::Varchar(text)) = args.first().and_then(|arg| match arg.node() {
                ExprKind::Literal(value) => Some(value),
                _ => None,
            })
            && args.len() == 1
        {
            let decimals = text
                .split_once('.')
                .map_or(0, |(_, rest)| {
                    rest.bytes().take_while(u8::is_ascii_digit).count()
                })
                .min(6) as u8;
            let narrowed = match resolved.ty.class {
                Class::Time => Ty::time(decimals),
                _ => Ty::datetime(decimals),
            };
            result = call(func, narrowed, args.to_vec());
        }
        Ok(result)
    }

    /// The calls that read the statement or the session.
    fn session_call(&mut self, name: &str, args: &[&Expr]) -> Result<Option<BoundExpr>> {
        let text = |len| Ty::text(len, CollationId::UTF8MB3_GENERAL_CI, coercibility::SYSTEM);
        Ok(Some(match (name, args.len()) {
            (
                "NOW" | "CURRENT_TIMESTAMP" | "LOCALTIME" | "LOCALTIMESTAMP" | "UTC_TIMESTAMP"
                | "SYSDATE" | "CURTIME" | "CURRENT_TIME" | "UTC_TIME",
                0 | 1,
            ) => {
                let digits = args
                    .first()
                    .map_or(Ok(0), |digits| clock_digits(digits, name))?;
                let (func, ty) = match name {
                    "UTC_TIMESTAMP" => (Func::UtcNow, Ty::datetime(digits)),
                    "SYSDATE" => (Func::SysDate, Ty::datetime(digits)),
                    "CURTIME" | "CURRENT_TIME" => (Func::CurTime, Ty::time(digits)),
                    "UTC_TIME" => (Func::UtcTime, Ty::time(digits)),
                    _ => (Func::Now, Ty::datetime(digits)),
                };
                call(func, ty, Vec::new())
            }
            ("CURDATE" | "CURRENT_DATE", 0) => call(Func::CurDate, Ty::DATE, Vec::new()),
            ("UTC_DATE", 0) => call(Func::UtcDate, Ty::DATE, Vec::new()),
            ("DATABASE" | "SCHEMA", 0) => call(
                Func::SystemVariable,
                text(64),
                vec![BoundExpr::literal(
                    self.host
                        .selected_schema()
                        .map_or(Value::Null, |schema| Value::Varchar(schema.to_lowercase())),
                )],
            ),
            ("VERSION", 0) => typed(
                BoundExpr::literal(Value::Varchar(
                    crate::dialect::mysql::variables::SERVER_VERSION.into(),
                )),
                text(60),
            ),
            ("USER" | "SESSION_USER" | "SYSTEM_USER" | "CURRENT_USER", 0) => {
                let user = self.host.session_value(SessionValue::UserName);
                let host = BoundExpr::literal(Value::Varchar("@%".into()));
                // MySQL reports the session identity functions as nullable.
                call(
                    Func::SystemVariable,
                    text(288),
                    vec![call(Func::Concat, text(288), vec![user, host])],
                )
            }
            ("CURRENT_ROLE", 0) => call(
                Func::SystemVariable,
                text(288),
                vec![BoundExpr::literal(Value::Varchar("NONE".into()))],
            ),
            ("CONNECTION_ID", 0) => self.host.session_value(SessionValue::ConnectionId),
            ("LAST_INSERT_ID", 0) => typed(
                self.host.session_value(SessionValue::LastInsertId),
                Ty::UINT,
            ),
            ("LAST_INSERT_ID", 1) => {
                let value = self.bind(args[0])?;
                self.resolved(Func::SetInsertId, "last_insert_id", vec![value])?
            }
            ("ROW_COUNT", 0) => self.host.session_value(SessionValue::RowCount),
            ("FOUND_ROWS", 0) => self.host.session_value(SessionValue::FoundRows),
            ("DATE_ADD" | "ADDDATE" | "DATE_SUB" | "SUBDATE", 2) => {
                let negative = name.contains("SUB");
                if let Expr::Interval(interval) = args[1] {
                    return self.date_add(args[0], interval, negative).map(Some);
                }
                if name.starts_with("DATE_") {
                    return Err(DbError::Syntax(format!("{name} takes an INTERVAL")));
                }
                let bound = vec![self.bind(args[0])?, self.bind(args[1])?];
                let unit = Unit::Day;
                self.resolved(Func::DateAdd { unit, negative }, "date_add_interval", bound)?
            }
            ("INSTR", 2) => {
                let bound = vec![self.bind(args[1])?, self.bind(args[0])?];
                self.resolved(Func::Locate, "locate", bound)?
            }
            ("VALUES", 1) => return Ok(None),
            ("ICU_VERSION", 0) => {
                typed(BoundExpr::literal(Value::Varchar("77.1".into())), text(60))
            }
            _ => return Ok(None),
        }))
    }

    /// The calls and operators with their own syntax.
    fn form(&mut self, form: &MySqlExpr) -> Result<BoundExpr> {
        Ok(match form {
            MySqlExpr::Truth(value) => condition(self.bind(value)?),
            MySqlExpr::IntervalIndex(args) => {
                let bound = self.all(args)?;
                self.resolved(Func::Interval, "interval", bound)?
            }
            MySqlExpr::TimestampDiff { unit: of, from, to } => {
                let bound = vec![self.bind(from)?, self.bind(to)?];
                self.resolved(Func::TimestampDiff(unit(of)?), "timestampdiff", bound)?
            }
            MySqlExpr::TimestampAdd {
                unit: of,
                amount,
                instant,
            } => {
                let amount = self.bind(amount)?;
                let bound = vec![self.bind(instant)?, amount];
                let func = Func::DateAdd {
                    unit: unit(of)?,
                    negative: false,
                };
                self.resolved(func, "date_add_interval", bound)?
            }
            MySqlExpr::GetFormat { kind, style } => {
                let kind = BoundExpr::literal(Value::Varchar(kind.value.to_uppercase()));
                let style = self.bind(style)?;
                self.resolved(Func::GetFormat, "get_format", vec![kind, style])?
            }
            MySqlExpr::Introduced { charset, value } => introduced(charset_named(charset)?, value)?,
            MySqlExpr::ConvertUsing { expr, charset } => {
                let charset = charset_named(charset)?;
                let inner = self.bind(expr)?;
                let len = ty(&inner).len;
                let target = if charset == CharsetId::BINARY {
                    Ty::binary(len)
                } else {
                    Ty::text(len, charset.default_collation(), coercibility::IMPLICIT)
                };
                call(Func::ConvertUsing, target, vec![inner])
            }
            MySqlExpr::Char { args, charset } => {
                let bound = self.all(args)?;
                let len = bound.len() as u32 * 4;
                let target = match charset.as_deref() {
                    None => Ty::binary(len),
                    Some(name) if name.eq_ignore_ascii_case("binary") => Ty::binary(len),
                    Some(name) => Ty::text(
                        len,
                        charset_named(name)?.default_collation(),
                        coercibility::LITERAL,
                    ),
                };
                call(Func::CharFn, target, bound)
            }
            MySqlExpr::WeightString { expr, cut } => {
                let mut bound = vec![self.bind(expr)?];
                let len = ty(&bound[0]).len.saturating_mul(32);
                if let Some((length, _)) = cut {
                    bound.push(number(&length.to_string())?);
                }
                let binary = matches!(cut, Some((_, true)));
                BoundExpr::scalar(
                    ScalarFunc::MySql(
                        Call::new(Func::WeightString, Ty::binary(len)).flagged(binary),
                    ),
                    bound,
                )
            }
            MySqlExpr::JsonValue {
                document,
                path,
                on_empty,
                on_error,
            } => {
                let mut bound = vec![self.bind(document)?, self.bind(path)?];
                let mut response = |response: &JsonFallback| -> Result<(i64, BoundExpr)> {
                    Ok(match response {
                        JsonFallback::Null => (0, BoundExpr::literal(Value::Null)),
                        JsonFallback::Error => (1, BoundExpr::literal(Value::Null)),
                        JsonFallback::Default(value) => (2, self.bind(value)?),
                    })
                };
                let (empty, empty_default) = response(on_empty)?;
                let (error, error_default) = response(on_error)?;
                bound.extend([
                    BoundExpr::literal(Value::Int64(empty | error << 2)),
                    empty_default,
                    error_default,
                ]);
                call(
                    Func::JsonValue,
                    Ty::text(512, CollationId::UTF8MB4_0900_AI_CI, coercibility::IMPLICIT),
                    bound,
                )
            }
            MySqlExpr::MemberOf { value, array } => {
                let bound = vec![self.bind(value)?, self.bind(array)?];
                call(Func::MemberOf, Ty::BOOL, bound)
            }
            MySqlExpr::SoundsLike { left, right } => {
                let mut sound = |expr: &Expr| {
                    let arg = self.bind(expr)?;
                    self.resolved(Func::Soundex, "soundex", vec![arg])
                };
                let (left, right) = (sound(left)?, sound(right)?);
                self.compare_bound(left, Some(CompareOp::Eq), right)?
            }
            MySqlExpr::Match {
                columns,
                query,
                mode,
            } => {
                let mode = match mode {
                    AstMatchMode::Boolean => MatchMode::Boolean,
                    AstMatchMode::Expansion => MatchMode::Expansion,
                    AstMatchMode::Natural => MatchMode::NaturalLanguage,
                };
                let mut bound = vec![self.bind(query)?];
                bound.append(&mut self.all(columns)?);
                self.host.full_text(mode, bound, self.scope)?
            }
        })
    }
}

/// The unit an `INTERVAL`, `EXTRACT` or `TIMESTAMPADD` names.
fn unit(field: &DateTimeField) -> Result<Unit> {
    let written = field.to_string();
    Unit::parse(&written).ok_or_else(|| DbError::Syntax(format!("`{written}` is no interval unit")))
}

/// The result of a branch in the common type.
fn branch(result: BoundExpr, common: Ty) -> BoundExpr {
    let of = ty(&result);
    if of.class == common.class && !common.is_textual()
        || of.class == Class::Null && constant(&result).is_some()
    {
        return result;
    }
    if of.class == Class::Str && common.class == Class::Str && of.collation == common.collation {
        return result;
    }
    call(Func::Coalesce, common, vec![result])
}

/// Whether the values of `expr` are truth values rather than numbers.
fn yields_truth(expr: ExprRef<'_>) -> bool {
    match expr.node() {
        ExprKind::Literal(value) => matches!(value, Value::Bool(_)),
        ExprKind::Scalar {
            func: ScalarFunc::MySql(call),
            args,
        } => match call.func {
            Func::Typed | Func::AnyValue | Func::Coalesce | Func::IfNull | Func::If => {
                args.iter().any(yields_truth)
            }
            _ => call.ty == Ty::BOOL,
        },
        ExprKind::Column { data_type, .. } => *data_type == DataType::Bool,
        _ => expr.data_type() == DataType::Bool,
    }
}

/// The name in `@name`.
fn variable_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Identifier(ident) if ident.quote_style.is_none() => ident
            .value
            .strip_prefix('@')
            .filter(|name| !name.starts_with('@'))
            .map(str::to_string),
        _ => None,
    }
}

fn unnested(expr: &Expr) -> &Expr {
    match expr {
        Expr::Nested(inner) => unnested(inner),
        other => other,
    }
}

fn comparison(op: &BinaryOperator) -> Option<CompareOp> {
    Some(match op {
        BinaryOperator::Eq => CompareOp::Eq,
        BinaryOperator::NotEq => CompareOp::NotEq,
        BinaryOperator::Lt => CompareOp::Lt,
        BinaryOperator::LtEq => CompareOp::LtEq,
        BinaryOperator::Gt => CompareOp::Gt,
        BinaryOperator::GtEq => CompareOp::GtEq,
        _ => return None,
    })
}

/// The expressions among the arguments of a call.
pub fn arguments(function: &Function) -> Vec<&Expr> {
    use trixdb_syntax::ast::FunctionArg;
    match &function.args {
        FunctionArguments::List(list) => list
            .args
            .iter()
            .filter_map(|arg| match arg {
                FunctionArg::Unnamed(expr) => Some(expr),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn function_of(name: &str) -> Option<trixdb_ir::mysql::Signature> {
    function(name)
}

/// A number as written: an integer, an exact decimal that keeps its digits, or
/// a double when it has an exponent.
fn number(text: &str) -> Result<BoundExpr> {
    if text.contains(['e', 'E']) {
        let value: f64 = text
            .parse()
            .map_err(|_| DbError::Syntax(format!("`{text}` is no number")))?;
        if value.is_infinite() {
            return Err(my(
                1367,
                format!("Illegal double '{text}' value found during parsing"),
            ));
        }
        return Ok(BoundExpr::literal(Value::Float64(value)));
    }
    if !text.contains('.') {
        if let Ok(value) = text.parse::<i64>() {
            return Ok(BoundExpr::literal(Value::Int64(value)));
        }
        if let Ok(value) = text.parse::<u64>() {
            return Ok(BoundExpr::literal(Value::Decimal(value.into())));
        }
    }
    let digits = text.trim_start_matches('-');
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let value = match trixdb_core::numeric::parse_exact_decimal(text.trim_end_matches('.')) {
        Ok(value) => value,
        Err(_) => {
            return Ok(BoundExpr::literal(Value::Float64(
                text.parse().unwrap_or(0.0),
            )));
        }
    };
    let scale = fraction.len().min(30) as u8;
    let whole = whole.trim_start_matches('0').len() as u32;
    let literal = BoundExpr::literal(Value::Decimal(value));
    Ok(call(
        Func::Typed,
        Ty::decimal((whole + u32::from(scale)).max(1), scale),
        vec![literal],
    ))
}

fn bytes_literal(bytes: Vec<u8>) -> BoundExpr {
    BoundExpr::literal(Value::Bytes(bytes))
}

fn hex(digits: &str) -> Result<Vec<u8>> {
    let digits = if digits.len() % 2 == 1 {
        format!("0{digits}")
    } else {
        digits.to_string()
    };
    (0..digits.len() / 2)
        .map(|at| {
            u8::from_str_radix(&digits[at * 2..at * 2 + 2], 16)
                .map_err(|_| DbError::Syntax(format!("`{digits}` is not hexadecimal")))
        })
        .collect()
}

fn bits(digits: &str) -> Result<Vec<u8>> {
    if !digits.bytes().all(|b| matches!(b, b'0' | b'1')) {
        return Err(DbError::Syntax(format!("`{digits}` is not binary")));
    }
    let padded = format!("{}{digits}", "0".repeat((8 - digits.len() % 8) % 8));
    Ok((0..padded.len() / 8)
        .map(|at| u8::from_str_radix(&padded[at * 8..at * 8 + 8], 2).unwrap_or(0))
        .collect())
}

pub fn charset_named(name: &str) -> Result<CharsetId> {
    let charset = CharsetId::from_name(name)
        .ok_or_else(|| my(1115, format!("Unknown character set: '{name}'")))?;
    if charset.is_supported() {
        Ok(charset)
    } else {
        Err(DbError::Unsupported(format!(
            "this build has no conversion for character set {name}"
        )))
    }
}

pub fn collation_named(name: &str) -> Result<CollationId> {
    let collation = CollationId::from_name(name)
        .ok_or_else(|| my(1273, format!("Unknown collation: '{name}'")))?;
    if collation.is_supported() {
        Ok(collation)
    } else {
        Err(DbError::Unsupported(format!(
            "this build has no weights for collation {name}"
        )))
    }
}

/// A literal read in the character set its introducer names.
fn introduced(charset: CharsetId, value: &AstValue) -> Result<BoundExpr> {
    let bytes = match value {
        AstValue::Hex(digits) => hex(digits)?,
        AstValue::Bits(digits) => bits(digits)?,
        AstValue::String(text) => text.as_bytes().to_vec(),
        _ => return Err(DbError::Syntax("an introducer needs a literal".into())),
    };
    if charset == CharsetId::BINARY {
        let len = bytes.len() as u32;
        return Ok(typed(
            bytes_literal(bytes),
            Ty {
                coercibility: coercibility::SYSTEM,
                ..Ty::binary(len)
            },
        ));
    }
    let text = charset.decode(&bytes).map_err(|at| {
        let shown: String = bytes[at.min(bytes.len())..]
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect();
        my(
            1300,
            format!("Invalid {} character string: '{shown}'", charset.name()),
        )
    })?;
    let len = text.chars().count() as u32;
    Ok(call(
        Func::Typed,
        Ty::text(len, charset.default_collation(), coercibility::LITERAL),
        vec![BoundExpr::literal(Value::Varchar(text))],
    ))
}

/// The fraction digits of `NOW(3)`: an integer literal from 0 to 6.
fn clock_digits(argument: &Expr, name: &str) -> Result<u8> {
    let digits = match argument {
        Expr::Value(AstValue::Number(digits)) => digits.parse::<u32>().ok(),
        _ => None,
    }
    .ok_or_else(|| DbError::Syntax(format!("`{argument}` is no number of decimals")))?;
    if digits > 6 {
        return Err(my(
            1426,
            format!(
                "Too-big precision {digits} specified for '{}'. maximum is 6",
                name.to_ascii_lowercase()
            ),
        ));
    }
    Ok(digits as u8)
}

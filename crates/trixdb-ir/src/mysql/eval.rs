//! Evaluation of a resolved call: operators, control flow and numbers. Text,
//! dates, JSON, hashes and geometry have modules of their own.

use std::cell::OnceCell;
use std::cmp::Ordering;

use trixdb_core::{DbError, Decimal, RoundingStrategy, Row, Value};

use super::compare::{CompareMode, compare, like};
use super::convert::{self, DateRules, Int, int_value};
use super::func::{Call, Func};
use super::json::Json;
use super::temporal::Fields;
use super::{Class, Env, SqlModes, Ty, error, store};
use crate::EvalCtx;
use crate::expr::{ExprList, ExprRef};

type Result<T> = std::result::Result<T, DbError>;

/// The arguments of one call over one row, evaluated when they are read.
pub struct Args<'a> {
    call: Call,
    list: ExprList<'a>,
    row: &'a Row,
    ctx: &'a EvalCtx<'a>,
    env: &'a Env,
    seen: [OnceCell<Value>; 4],
}

impl<'a> Args<'a> {
    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn env(&self) -> &'a Env {
        self.env
    }

    pub fn call(&self) -> &Call {
        &self.call
    }

    pub fn expr(&self, at: usize) -> Option<ExprRef<'a>> {
        self.list.get(at)
    }

    /// Argument `at`, evaluated once however often it is read.
    pub fn value(&self, at: usize) -> Result<Value> {
        let cell = self.seen.get(at);
        if let Some(value) = cell.and_then(OnceCell::get) {
            return Ok(value.clone());
        }
        let Some(expr) = self.list.get(at) else {
            return Ok(Value::Null);
        };
        let value = expr.eval_ctx(self.row, self.ctx)?;
        if let Some(cell) = cell {
            let _ = cell.set(value.clone());
        }
        Ok(value)
    }

    pub fn ty(&self, at: usize) -> Ty {
        self.list.get(at).map_or(Ty::NULL, Ty::of)
    }

    pub fn text(&self, at: usize) -> Result<Option<String>> {
        Ok(convert::to_text(&self.value(at)?, &self.ty(at)))
    }

    pub fn bytes(&self, at: usize) -> Result<Option<Vec<u8>>> {
        Ok(convert::to_bytes(&self.value(at)?, &self.ty(at)))
    }

    /// The number a member of an ENUM or SET column stands for.
    fn member_number(&self, at: usize) -> Result<Option<u64>> {
        member_number(self.list.get(at), &self.value(at)?)
    }

    pub fn int(&self, at: usize) -> Result<Option<Int>> {
        let ty = self.ty(at);
        if matches!(ty.class, Class::Enum | Class::Set) {
            return Ok(self.member_number(at)?.map(Int::from));
        }
        convert::to_int(&self.value(at)?, &ty, self.env)
    }

    pub fn double(&self, at: usize) -> Result<Option<f64>> {
        let ty = self.ty(at);
        if matches!(ty.class, Class::Enum | Class::Set) {
            return Ok(self.member_number(at)?.map(|n| n as f64));
        }
        convert::to_double(&self.value(at)?, &ty, self.env)
    }

    pub fn decimal(&self, at: usize) -> Result<Option<Decimal>> {
        let ty = self.ty(at);
        if matches!(ty.class, Class::Enum | Class::Set) {
            return Ok(self.member_number(at)?.map(Decimal::from));
        }
        convert::to_decimal(&self.value(at)?, &ty, self.env)
    }

    pub fn truth(&self, at: usize) -> Result<Option<bool>> {
        let ty = self.ty(at);
        if matches!(ty.class, Class::Enum | Class::Set) {
            return Ok(self.member_number(at)?.map(|n| n != 0));
        }
        convert::to_truth(&self.value(at)?, &ty, self.env)
    }

    pub fn datetime(&self, at: usize, rules: DateRules) -> Result<Option<Fields>> {
        convert::to_datetime(&self.value(at)?, &self.ty(at), rules, self.env)
    }

    pub fn time(&self, at: usize) -> Result<Option<Fields>> {
        convert::to_time(&self.value(at)?, &self.ty(at), self.env)
    }

    /// Text as a value of the call's type.
    pub fn out(&self, text: String) -> Value {
        convert::text_value(text, &self.call.ty)
    }

    /// The value of a branch, in the common type of all of them.
    fn branch(&self, at: usize) -> Result<Value> {
        let value = self.value(at)?;
        store::adapt(&value, &self.ty(at), &self.call.ty, self.env)
    }

    fn compare(&self, mode: CompareMode, a: usize, b: usize) -> Result<Option<Ordering>> {
        let (x, y) = (self.numbered(mode, a)?, self.numbered(mode, b)?);
        compare(mode, (&x.0, &x.1), (&y.0, &y.1), self.env)
    }

    /// Argument `at` ready to be compared in `mode`: a member of an ENUM
    /// becomes its number where numbers are compared.
    fn numbered(&self, mode: CompareMode, at: usize) -> Result<(Value, Ty)> {
        let ty = self.ty(at);
        if matches!(ty.class, Class::Enum | Class::Set)
            && matches!(
                mode,
                CompareMode::Int | CompareMode::Decimal | CompareMode::Real
            )
        {
            let number = self.member_number(at)?;
            return Ok((
                number.map_or(Value::Null, |n| int_value(Int::from(n))),
                Ty::UINT,
            ));
        }
        Ok((self.value(at)?, ty))
    }
}

/// The number the text of an ENUM or SET expression stands for.
pub fn member_number(expr: Option<ExprRef<'_>>, value: &Value) -> Result<Option<u64>> {
    if value.is_null() {
        return Ok(None);
    }
    let Some(expr) = expr else {
        return Ok(None);
    };
    Ok(trixdb_core::Domain::from_data_type(&expr.data_type())?.member_number(value))
}

/// Evaluate `call` over `row`.
pub fn eval(call: Call, list: ExprList<'_>, row: &Row, ctx: &EvalCtx<'_>) -> Result<Value> {
    let env = list
        .env()
        .map_or_else(|| Env::detached(), std::convert::AsRef::as_ref);
    let args = Args {
        call,
        list,
        row,
        ctx,
        env,
        seen: Default::default(),
    };
    evaluate(call.func, &args)
}

fn truth_value(truth: Option<bool>) -> Value {
    truth.map_or(Value::Null, |truth| Value::Int64(i64::from(truth)))
}

fn real_value(value: f64) -> Result<Value> {
    if value.is_finite() {
        Ok(Value::Float64(value))
    } else {
        Err(out_of_range("DOUBLE", ""))
    }
}

pub(super) fn out_of_range(kind: &str, shown: &str) -> DbError {
    error(1690, format!("{kind} value is out of range in '{shown}'"))
}

/// How an expression reads in a message.
fn shown(args: &Args<'_>, operator: &str) -> String {
    let one = |at: usize| {
        args.expr(at)
            .map_or(String::new(), |expr| match expr.node() {
                crate::expr::ExprKind::Literal(value) => {
                    let text = convert::to_text(value, &Ty::of_value(value));
                    match (value, text) {
                        (Value::Varchar(_), Some(text)) => format!("'{text}'"),
                        (_, Some(text)) => text,
                        (_, None) => "NULL".to_string(),
                    }
                }
                _ => "?".to_string(),
            })
    };
    if args.len() == 1 {
        format!("{operator}({})", one(0))
    } else {
        format!("({} {operator} {})", one(0), one(1))
    }
}

/// An integer result within the range of its type.
fn checked_int(args: &Args<'_>, value: Option<Int>, operator: &str) -> Result<Value> {
    let unsigned = args.call.ty.unsigned;
    let range = if unsigned {
        0..=Int::from(u64::MAX)
    } else {
        Int::from(i64::MIN)..=Int::from(i64::MAX)
    };
    match value.filter(|value| range.contains(value)) {
        Some(value) => Ok(int_value(value)),
        None => Err(out_of_range(
            if unsigned {
                "BIGINT UNSIGNED"
            } else {
                "BIGINT"
            },
            &shown(args, operator),
        )),
    }
}

fn division_by_zero(env: &Env) -> Result<Value> {
    if env.modes.has(SqlModes::ERROR_FOR_DIVISION_BY_ZERO) {
        if env.strict_write() {
            return Err(DbError::DivisionByZero);
        }
        env.warn(1365, "Division by 0")?;
    }
    Ok(Value::Null)
}

fn arithmetic(func: Func, args: &Args<'_>) -> Result<Value> {
    let ty = args.call.ty;
    let operator = match func {
        Func::Add => "+",
        Func::Sub => "-",
        Func::Mul => "*",
        Func::Div => "/",
        Func::IntDiv => "DIV",
        _ => "%",
    };
    match ty.class {
        Class::Int if func == Func::IntDiv && !(is_integer(args, 0) && is_integer(args, 1)) => {
            let (Some(a), Some(b)) = (args.decimal(0)?, args.decimal(1)?) else {
                return Ok(Value::Null);
            };
            if b.is_zero() {
                return division_by_zero(args.env);
            }
            let quotient = quotient(a, b, 0).and_then(|q| q.to_i128());
            checked_int(args, quotient, operator)
        }
        Class::Int => {
            let (Some(a), Some(b)) = (args.int(0)?, args.int(1)?) else {
                return Ok(Value::Null);
            };
            let value = match func {
                Func::Add => a.checked_add(b),
                Func::Sub => a.checked_sub(b),
                Func::Mul => a.checked_mul(b),
                _ if b == 0 => return division_by_zero(args.env),
                Func::IntDiv => Some(a / b),
                _ => Some(a % b),
            };
            checked_int(args, value, operator)
        }
        Class::Decimal => {
            let (Some(a), Some(b)) = (args.decimal(0)?, args.decimal(1)?) else {
                return Ok(Value::Null);
            };
            let overflow = || out_of_range("DECIMAL", &shown(args, operator));
            let value = match func {
                Func::Add => a.checked_add(b),
                Func::Sub => a.checked_sub(b),
                Func::Mul => a.checked_mul(b),
                _ if b.is_zero() => return division_by_zero(args.env),
                Func::Div => quotient(a, b, ty.dec),
                _ => a.checked_rem(b),
            }
            .ok_or_else(overflow)?;
            let strategy = RoundingStrategy::MidpointAwayFromZero;
            let value = match func {
                Func::Div => value,
                _ => value
                    .round_to_scale(i32::from(ty.dec), strategy)
                    .unwrap_or(value),
            };
            Ok(Value::Decimal(value))
        }
        _ => {
            let (Some(a), Some(b)) = (args.double(0)?, args.double(1)?) else {
                return Ok(Value::Null);
            };
            let value = match func {
                Func::Add => a + b,
                Func::Sub => a - b,
                Func::Mul => a * b,
                _ if b == 0.0 => return division_by_zero(args.env),
                Func::Div => a / b,
                _ => a % b,
            };
            if value.is_finite() {
                Ok(Value::Float64(value))
            } else {
                Err(out_of_range("DOUBLE", &shown(args, operator)))
            }
        }
    }
}

fn is_integer(args: &Args<'_>, at: usize) -> bool {
    matches!(
        args.ty(at).class,
        Class::Int | Class::Year | Class::Bit | Class::Null
    )
}

/// `a / b` cut after `scale` digits, as MySQL's decimal division rounds down
/// the digits it does not keep and then rounds the last one.
fn quotient(a: Decimal, b: Decimal, scale: u8) -> Option<Decimal> {
    let value = a.checked_div(b)?;
    let strategy = if scale == 0 {
        RoundingStrategy::ToZero
    } else {
        RoundingStrategy::MidpointAwayFromZero
    };
    value.round_to_scale(i32::from(scale), strategy)
}

fn bits(func: Func, args: &Args<'_>) -> Result<Value> {
    if args.call.ty.is_binary_text() {
        let Some(a) = args.bytes(0)? else {
            return Ok(Value::Null);
        };
        if matches!(func, Func::BitAnd | Func::BitOr | Func::BitXor) {
            let Some(b) = args.bytes(1)? else {
                return Ok(Value::Null);
            };
            if a.len() != b.len() {
                return Err(error(
                    3513,
                    "Binary operands of bitwise operators must be of equal length",
                ));
            }
            let apply = |x: u8, y: u8| match func {
                Func::BitAnd => x & y,
                Func::BitOr => x | y,
                _ => x ^ y,
            };
            return Ok(Value::Bytes(
                a.into_iter().zip(b).map(|(x, y)| apply(x, y)).collect(),
            ));
        }
        if func == Func::BitNot {
            return Ok(Value::Bytes(a.into_iter().map(|byte| !byte).collect()));
        }
        let Some(by) = args.int(1)? else {
            return Ok(Value::Null);
        };
        let width = a.len() * 8;
        let by = usize::try_from(by).unwrap_or(width).min(width);
        let bit = |at: usize| a[at / 8] >> (7 - at % 8) & 1;
        let mut out = vec![0u8; a.len()];
        for at in 0..width {
            let from = if func == Func::ShiftLeft {
                at.checked_add(by).filter(|from| *from < width)
            } else {
                at.checked_sub(by)
            };
            if let Some(from) = from {
                out[at / 8] |= bit(from) << (7 - at % 8);
            }
        }
        return Ok(Value::Bytes(out));
    }
    let Some(a) = args.int(0)? else {
        return Ok(Value::Null);
    };
    let a = a as u64;
    if func == Func::BitNot {
        return Ok(int_value(Int::from(!a)));
    }
    let Some(b) = args.int(1)? else {
        return Ok(Value::Null);
    };
    let b = b as u64;
    let shift = u32::try_from(b).unwrap_or(64);
    Ok(int_value(Int::from(match func {
        Func::BitAnd => a & b,
        Func::BitOr => a | b,
        Func::BitXor => a ^ b,
        Func::ShiftLeft => a.checked_shl(shift).unwrap_or(0),
        _ => a.checked_shr(shift).unwrap_or(0),
    })))
}

/// `ROUND` and `TRUNCATE`.
fn round(func: Func, args: &Args<'_>) -> Result<Value> {
    let ty = args.call.ty;
    let truncate = func == Func::Truncate;
    let places = if args.len() > 1 {
        match args.int(1)? {
            Some(places) => places.clamp(-100, 100) as i32,
            None => return Ok(Value::Null),
        }
    } else {
        0
    };
    let strategy = if truncate {
        RoundingStrategy::ToZero
    } else {
        RoundingStrategy::MidpointAwayFromZero
    };
    Ok(match ty.class {
        Class::Int => {
            let Some(value) = args.int(0)? else {
                return Ok(Value::Null);
            };
            if places >= 0 {
                return Ok(int_value(value));
            }
            let Some(unit) = 10i128.checked_pow(places.unsigned_abs()) else {
                return Ok(Value::Int64(0));
            };
            let cut = value / unit * unit;
            let rounded = if !truncate && (value % unit).abs() >= unit / 2 {
                cut + unit * value.signum()
            } else {
                cut
            };
            return checked_int(args, Some(rounded), "round");
        }
        Class::Decimal => {
            let Some(value) = args.decimal(0)? else {
                return Ok(Value::Null);
            };
            Value::Decimal(
                value
                    .round_to_scale(places.min(i32::from(ty.dec)), strategy)
                    .unwrap_or(value),
            )
        }
        _ => {
            let Some(value) = args.double(0)? else {
                return Ok(Value::Null);
            };
            let unit = 10f64.powi(places.abs());
            let scaled = if places < 0 {
                value / unit
            } else {
                value * unit
            };
            if !scaled.is_finite() {
                return Ok(Value::Float64(value));
            }
            let whole = if truncate {
                scaled.trunc()
            } else {
                scaled.round_ties_even()
            };
            Value::Float64(if places < 0 {
                whole * unit
            } else {
                whole / unit
            })
        }
    })
}

/// `CEIL` and `FLOOR`.
fn whole(func: Func, args: &Args<'_>) -> Result<Value> {
    let up = func == Func::Ceil;
    Ok(match args.ty(0).class {
        Class::Int | Class::Year | Class::Bit => args.int(0)?.map_or(Value::Null, int_value),
        Class::Decimal | Class::Date | Class::DateTime | Class::Time => match args.decimal(0)? {
            Some(value) => {
                let strategy = if up {
                    RoundingStrategy::ToPositiveInfinity
                } else {
                    RoundingStrategy::ToNegativeInfinity
                };
                let value = value.round_to_scale(0, strategy).unwrap_or(value);
                Value::Decimal(value)
            }
            None => Value::Null,
        },
        _ => match args.double(0)? {
            Some(value) => Value::Float64(if up { value.ceil() } else { value.floor() }),
            None => Value::Null,
        },
    })
}

/// A function of doubles that is undefined, and so NULL, for some of them.
fn real(args: &Args<'_>, apply: impl Fn(f64) -> Option<f64>) -> Result<Value> {
    match args.double(0)? {
        Some(value) => apply(value).map_or(Ok(Value::Null), real_value),
        None => Ok(Value::Null),
    }
}

fn logarithm(args: &Args<'_>, at: usize) -> Result<Option<f64>> {
    let Some(value) = args.double(at)? else {
        return Ok(None);
    };
    if value <= 0.0 {
        let warned = args.env.modes.has(SqlModes::ERROR_FOR_DIVISION_BY_ZERO);
        let message = "Invalid argument for logarithm";
        if warned || !args.env.strict_write() {
            args.env.warn(3020, message)?;
        }
        return Ok(None);
    }
    Ok(Some(value))
}

/// The generator of `RAND(seed)`.
#[derive(Debug)]
pub struct SeededRandom(u32, u32);

impl SeededRandom {
    const MAX: u32 = 0x3FFF_FFFF;

    fn new(seed: i64) -> Self {
        let seed = seed as u32;
        Self(
            seed.wrapping_mul(0x1_0001).wrapping_add(55_555_555) % Self::MAX,
            seed.wrapping_mul(0x1000_0001) % Self::MAX,
        )
    }

    fn next(&mut self) -> f64 {
        let max = u64::from(Self::MAX);
        self.0 = ((u64::from(self.0) * 3 + u64::from(self.1)) % max) as u32;
        self.1 = ((u64::from(self.0) + u64::from(self.1) + 33) % max) as u32;
        f64::from(self.0) / f64::from(Self::MAX)
    }
}

/// `CONV`: digits of one base in another.
fn conv(args: &Args<'_>) -> Result<Value> {
    let (Some(from), Some(to)) = (args.int(1)?, args.int(2)?) else {
        return Ok(Value::Null);
    };
    let Some(text) = args.text(0)? else {
        return Ok(Value::Null);
    };
    let valid = |base: Int| (2..=36).contains(&base.abs());
    if !valid(from) || !valid(to) {
        return Ok(Value::Null);
    }
    let base = from.unsigned_abs();
    let trimmed = text.trim_start();
    let (negative, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let mut value: u128 = 0;
    for c in digits.chars() {
        let Some(digit) = c.to_digit(36).filter(|digit| u128::from(*digit) < base) else {
            break;
        };
        value = value.saturating_mul(base).saturating_add(digit.into());
    }
    let value = if from < 0 {
        let limit = value.min(1 << 63) as i128;
        let signed = if negative {
            -limit
        } else {
            limit.min(i64::MAX.into())
        };
        signed as i64 as u64
    } else if value > u128::from(u64::MAX) {
        args.env
            .warn(1292, format!("Truncated incorrect DECIMAL value: '{text}'"))?;
        u64::MAX
    } else if negative {
        (value as u64).wrapping_neg()
    } else {
        value as u64
    };
    Ok(args.out(in_base(value, to)))
}

/// `value` written in `base`; a negative base writes it signed.
pub(super) fn in_base(value: u64, base: Int) -> String {
    let signed = base < 0 && (value as i64) < 0;
    let mut rest = if signed {
        (value as i64).unsigned_abs()
    } else {
        value
    };
    let base = base.unsigned_abs() as u64;
    let mut digits = Vec::new();
    loop {
        let digit = (rest % base) as u32;
        digits.push(
            char::from_digit(digit, 36)
                .unwrap_or('0')
                .to_ascii_uppercase(),
        );
        rest /= base;
        if rest == 0 {
            break;
        }
    }
    if signed {
        digits.push('-');
    }
    digits.iter().rev().collect()
}

#[allow(clippy::too_many_lines)]
fn evaluate(func: Func, args: &Args<'_>) -> Result<Value> {
    use Func::*;
    let env = args.env;
    let ty = args.call.ty;
    Ok(match func {
        Typed | SystemVariable => args.value(0)?,
        Cast => store::cast(&args.value(0)?, &args.ty(0), &ty, env).and_then(|value| {
            // A member of an ENUM is its number to a numeric type.
            if matches!(args.ty(0).class, Class::Enum | Class::Set)
                && !ty.is_textual()
                && !value.is_null()
            {
                let number = args.member_number(0)?.unwrap_or(0);
                store::cast(&int_value(Int::from(number)), &Ty::UINT, &ty, env)
            } else {
                Ok(value)
            }
        })?,
        ConvertUsing => store::convert_charset(&args.value(0)?, &args.ty(0), &ty, env)?,
        LocalTime => match args.value(0)? {
            Value::Timestamp(micros) if !super::temporal::is_uncalendared(micros) => {
                Value::Timestamp(env.to_local(micros))
            }
            other => other,
        },
        Add | Sub | Mul | Div | IntDiv | Mod => arithmetic(func, args)?,
        Neg => match ty.class {
            Class::Int => match args.int(0)? {
                Some(value) => checked_int(args, Some(-value), "-")?,
                None => Value::Null,
            },
            Class::Decimal => args
                .decimal(0)?
                .map_or(Value::Null, |value| Value::Decimal(-value)),
            _ => args
                .double(0)?
                .map_or(Value::Null, |value| Value::Float64(-value)),
        },
        BitAnd | BitOr | BitXor | BitNot | ShiftLeft | ShiftRight => bits(func, args)?,
        Truth => truth_value(args.truth(0)?),
        Not => truth_value(args.truth(0)?.map(|truth| !truth)),
        Xor => match (args.truth(0)?, args.truth(1)?) {
            (Some(a), Some(b)) => Value::Int64(i64::from(a != b)),
            _ => Value::Null,
        },
        Compare(op, mode) => {
            truth_value(args.compare(mode, 0, 1)?.map(|ordering| op.holds(ordering)))
        }
        NullSafeEqual(mode) => {
            let (a, b) = (args.value(0)?.is_null(), args.value(1)?.is_null());
            Value::Int64(i64::from(match (a, b) {
                (true, true) => true,
                (false, false) => args.compare(mode, 0, 1)? == Some(Ordering::Equal),
                _ => false,
            }))
        }
        Between { negated, mode } => {
            let low = args.compare(mode, 0, 1)?.map(Ordering::is_ge);
            if low == Some(false) {
                return Ok(Value::Int64(i64::from(negated)));
            }
            let high = args.compare(mode, 0, 2)?.map(Ordering::is_le);
            truth_value(
                match (low, high) {
                    (_, Some(false)) => Some(false),
                    (Some(true), Some(true)) => Some(true),
                    _ => None,
                }
                .map(|inside| inside != negated),
            )
        }
        In { negated } => {
            let mut unknown = args.value(0)?.is_null();
            let needle = args.ty(0);
            for at in 1..args.len() {
                let mode = super::compare::compare_mode(
                    "in",
                    &needle,
                    &args.ty(at),
                    (false, true),
                    env.connection_collation,
                )?;
                match args.compare(mode, 0, at)? {
                    Some(Ordering::Equal) => return Ok(Value::Int64(i64::from(!negated))),
                    None => unknown = true,
                    _ => {}
                }
            }
            if unknown {
                Value::Null
            } else {
                Value::Int64(i64::from(negated))
            }
        }
        Like {
            negated,
            escape,
            collation,
        } => match (args.text(0)?, args.text(1)?) {
            (Some(text), Some(pattern)) => Value::Int64(i64::from(
                like(&text, &pattern, escape, collation) != negated,
            )),
            _ => Value::Null,
        },
        LikeEscape { negated, collation } => {
            let escape = match args.text(2)? {
                None => Some('\\'),
                Some(text) => {
                    let mut chars = text.chars();
                    match (chars.next(), chars.next()) {
                        (first, None) => first,
                        _ => return Err(super::wrong_arguments("ESCAPE")),
                    }
                }
            };
            match (args.text(0)?, args.text(1)?) {
                (Some(text), Some(pattern)) => {
                    Value::Bool(like(&text, &pattern, escape, collation) != negated)
                }
                _ => Value::Null,
            }
        }
        If => {
            let at = if args.truth(0)? == Some(true) { 1 } else { 2 };
            args.branch(at)?
        }
        IfNull | Coalesce => {
            for at in 0..args.len() {
                if !args.value(at)?.is_null() {
                    return args.branch(at);
                }
            }
            Value::Null
        }
        NullIf(mode) => {
            if args.compare(mode, 0, 1)? == Some(Ordering::Equal) {
                Value::Null
            } else {
                args.value(0)?
            }
        }
        Greatest(mode) | Least(mode) => {
            let wanted = if matches!(func, Greatest(_)) {
                Ordering::Greater
            } else {
                Ordering::Less
            };
            for at in 0..args.len() {
                if args.value(at)?.is_null() {
                    return Ok(Value::Null);
                }
            }
            let mut best = 0;
            for at in 1..args.len() {
                if args.compare(mode, at, best)? == Some(wanted) {
                    best = at;
                }
            }
            args.branch(best)?
        }
        Interval => {
            let exact = (0..args.len()).all(|at| args.ty(at).is_exact());
            if args.value(0)?.is_null() {
                return Ok(Value::Int64(-1));
            }
            let mut count = 0;
            for at in 1..args.len() {
                if args.value(at)?.is_null() {
                    count = at;
                    continue;
                }
                let mode = if exact {
                    CompareMode::Decimal
                } else {
                    CompareMode::Real
                };
                if args.compare(mode, 0, at)? == Some(Ordering::Less) {
                    break;
                }
                count = at;
            }
            Value::Int64(count as i64)
        }
        IsNull => Value::Int64(i64::from(args.value(0)?.is_null())),
        Elt => match args.int(0)? {
            Some(at) if at >= 1 && at < args.len() as Int => args.branch(at as usize)?,
            _ => Value::Null,
        },
        Field => {
            if args.value(0)?.is_null() {
                return Ok(Value::Int64(0));
            }
            let types: Vec<Ty> = (0..args.len()).map(|at| args.ty(at)).collect();
            let mode = if types
                .iter()
                .all(|ty| ty.is_textual() || ty.class == Class::Null)
            {
                let (collation, _) = super::compare::aggregate_collation(
                    "field",
                    &types,
                    env.connection_collation,
                    true,
                )?;
                CompareMode::Text(collation)
            } else if types.iter().all(|ty| ty.class == Class::Int) {
                CompareMode::Int
            } else if types.iter().all(Ty::is_exact) {
                CompareMode::Decimal
            } else {
                CompareMode::Real
            };
            for at in 1..args.len() {
                if args.compare(mode, 0, at)? == Some(Ordering::Equal) {
                    return Ok(Value::Int64(at as i64));
                }
            }
            Value::Int64(0)
        }
        Abs => match ty.class {
            Class::Int | Class::Year | Class::Bit => match args.int(0)? {
                Some(value) => checked_int(args, Some(value.abs()), "abs")?,
                None => Value::Null,
            },
            Class::Decimal => args
                .decimal(0)?
                .map_or(Value::Null, |value| Value::Decimal(value.abs())),
            _ => args
                .double(0)?
                .map_or(Value::Null, |value| Value::Float64(value.abs())),
        },
        Ceil | Floor => whole(func, args)?,
        Round | Truncate => round(func, args)?,
        Sign => match args.ty(0).class {
            Class::Decimal | Class::Int => args.decimal(0)?.map_or(Value::Null, |value| {
                Value::Int64(match value.cmp(&Decimal::ZERO) {
                    Ordering::Less => -1,
                    Ordering::Equal => 0,
                    Ordering::Greater => 1,
                })
            }),
            _ => args.double(0)?.map_or(Value::Null, |value| {
                Value::Int64(if value > 0.0 {
                    1
                } else if value < 0.0 {
                    -1
                } else {
                    0
                })
            }),
        },
        Sqrt => real(args, |x| (x >= 0.0).then(|| x.sqrt()))?,
        Exp => real(args, |x| Some(x.exp()))?,
        Sin => real(args, |x| Some(x.sin()))?,
        Cos => real(args, |x| Some(x.cos()))?,
        Tan => real(args, |x| Some(x.tan()))?,
        Cot => match args.double(0)? {
            Some(0.0) => return Err(out_of_range("DOUBLE", "cot(0)")),
            Some(x) => real_value(1.0 / x.tan())?,
            None => Value::Null,
        },
        Asin => real(args, |x| (-1.0..=1.0).contains(&x).then(|| x.asin()))?,
        Acos => real(args, |x| (-1.0..=1.0).contains(&x).then(|| x.acos()))?,
        Atan if args.len() > 1 => match (args.double(0)?, args.double(1)?) {
            (Some(y), Some(x)) => Value::Float64(y.atan2(x)),
            _ => Value::Null,
        },
        Atan => real(args, |x| Some(x.atan()))?,
        Degrees => real(args, |x| Some(x * (180.0 / std::f64::consts::PI)))?,
        Radians => real(args, |x| Some(x * (std::f64::consts::PI / 180.0)))?,
        Pi => Value::Float64(std::f64::consts::PI),
        Pow => match (args.double(0)?, args.double(1)?) {
            (Some(x), Some(y)) => {
                let value = x.powf(y);
                if value.is_finite() {
                    Value::Float64(value)
                } else {
                    return Err(out_of_range("DOUBLE", "pow"));
                }
            }
            _ => Value::Null,
        },
        Ln => logarithm(args, 0)?.map_or(Value::Null, |x| Value::Float64(x.ln())),
        Log2 => logarithm(args, 0)?.map_or(Value::Null, |x| Value::Float64(x.log2())),
        Log10 => logarithm(args, 0)?.map_or(Value::Null, |x| Value::Float64(x.log10())),
        Log if args.len() > 1 => {
            let Some(base) = logarithm(args, 0)? else {
                return Ok(Value::Null);
            };
            let Some(value) = logarithm(args, 1)? else {
                return Ok(Value::Null);
            };
            if base == 1.0 {
                return division_by_zero(env);
            }
            Value::Float64(value.ln() / base.ln())
        }
        Log => logarithm(args, 0)?.map_or(Value::Null, |x| Value::Float64(x.ln())),
        Rand if args.len() == 0 => Value::Float64(super::crypto::random_unit()),
        Rand => {
            let seed = args.int(0)?.unwrap_or(0) as i64;
            let constant = args
                .expr(0)
                .is_some_and(|expr| matches!(expr.node(), crate::expr::ExprKind::Literal(_)));
            if !constant {
                return Ok(Value::Float64(SeededRandom::new(seed).next()));
            }
            let place = args.expr(0).map_or(0, |expr| expr.address());
            let mut seeded = env.seeded.lock().unwrap_or_else(|e| e.into_inner());
            Value::Float64(
                seeded
                    .entry(place)
                    .or_insert_with(|| SeededRandom::new(seed))
                    .next(),
            )
        }
        Crc32 => args.bytes(0)?.map_or(Value::Null, |bytes| {
            Value::Int64(i64::from(super::crypto::crc32(&bytes)))
        }),
        Conv => conv(args)?,
        Bin | Oct => {
            let base = if func == Bin { 2 } else { 8 };
            args.int(0)?
                .map_or(Value::Null, |value| args.out(in_base(value as u64, base)))
        }
        BitCount => {
            if args.ty(0).is_binary_text()
                && !convert::is_number_like_bytes(&args.value(0)?, &args.ty(0))
            {
                args.bytes(0)?.map_or(Value::Null, |bytes| {
                    Value::Int64(bytes.iter().map(|byte| i64::from(byte.count_ones())).sum())
                })
            } else {
                args.int(0)?.map_or(Value::Null, |value| {
                    Value::Int64(i64::from((value as u64).count_ones()))
                })
            }
        }
        NamedLock(op) => {
            let name = if op == super::NamedLockOp::ReleaseAll {
                None
            } else {
                let name = args.text(0)?;
                let Some(ref text) = name else {
                    return Err(super::error(
                        3057,
                        "Incorrect user-level lock name 'NULL'. The name is empty, NULL, or can not be expressed in the current character-set.",
                    ));
                };
                if text.is_empty() {
                    return Err(super::error(
                        3057,
                        "Incorrect user-level lock name ''. The name is empty, NULL, or can not be expressed in the current character-set.",
                    ));
                }
                if text.chars().count() > 64 {
                    return Err(super::error(
                        4163,
                        format!("User-level lock name '{text}' should not exceed 64 characters."),
                    ));
                }
                name
            };
            let timeout = if op == super::NamedLockOp::Acquire {
                args.double(1)?.unwrap_or(0.0)
            } else {
                0.0
            };
            let service = env
                .named_locks
                .0
                .as_ref()
                .ok_or_else(|| DbError::Unsupported("named locks require a session".into()))?;
            service.execute(op, name.as_deref(), timeout, &env.cancel)?
        }
        Sleep => {
            let Some(seconds) = args.double(0)?.filter(|seconds| *seconds >= 0.0) else {
                return Err(super::wrong_arguments("sleep."));
            };
            // Waiting is cut into steps so that a cancelled statement ends.
            #[cfg(not(target_arch = "wasm32"))]
            {
                let until = std::time::Instant::now()
                    + std::time::Duration::from_secs_f64(seconds.min(31_536_000.0));
                while let Some(rest) = until.checked_duration_since(std::time::Instant::now()) {
                    if env.is_cancelled() {
                        return Ok(Value::Int64(1));
                    }
                    std::thread::sleep(rest.min(std::time::Duration::from_millis(20)));
                }
            }
            let _ = seconds;
            Value::Int64(0)
        }
        Benchmark => {
            let Some(count) = args.int(0)?.filter(|count| *count >= 0) else {
                return Ok(Value::Null);
            };
            if let Some(expr) = args.expr(1) {
                for _ in 0..count {
                    expr.eval_ctx(args.row, args.ctx)?;
                    if env.is_cancelled() {
                        return Err(DbError::Cancelled);
                    }
                }
            }
            Value::Int64(0)
        }
        AnyValue => args.value(0)?,
        NameConst => args.value(1)?,
        JsonItem => Value::Varchar(Json::of(&args.value(0)?, &args.ty(0))?.to_string()),
        RowKey => {
            let mut key = Vec::new();
            for at in 0..args.len() {
                let value = args.value(at)?;
                let part = match &value {
                    Value::Null => return Ok(Value::Null),
                    Value::Varchar(text) => args.ty(at).collation.sort_key(text),
                    _ => convert::to_bytes(&value, &args.ty(at)).unwrap_or_default(),
                };
                key.extend((part.len() as u32).to_be_bytes());
                key.extend(part);
            }
            Value::Bytes(key)
        }
        Variable => {
            let name = args.text(0)?.unwrap_or_default();
            env.variables.get(&name).0
        }
        AssignVariable => {
            let name = args.text(0)?.unwrap_or_default();
            let value = args.value(1)?;
            env.variables.set(&name, value.clone(), args.ty(1));
            value
        }
        SetInsertId => {
            let id = args.int(0)?;
            env.diagnostics.set_insert_id(id.unwrap_or(0) as u64);
            id.map_or(Value::Null, int_value)
        }
        Match { mode, table, index } => {
            let source = env.fulltext_source().ok_or_else(|| {
                DbError::Unsupported("MATCH ... AGAINST requires a read context".into())
            })?;
            let corpus = source.corpus(table, index)?;
            let query = args.text(0)?;
            let mut columns = Vec::with_capacity(args.len().saturating_sub(1));
            for at in 1..args.len() {
                columns.push(args.text(at)?.unwrap_or_default());
            }
            Value::Float64(super::fulltext::evaluate(
                mode,
                &corpus,
                query.as_deref(),
                &columns,
            ))
        }
        JsonArray
        | JsonObject
        | JsonQuote
        | JsonUnquote
        | JsonExtract
        | JsonValid
        | JsonType
        | JsonDepth
        | JsonLength
        | JsonKeys
        | JsonContains
        | JsonContainsPath
        | JsonOverlaps
        | JsonSearch
        | JsonSet
        | JsonInsert
        | JsonReplace
        | JsonRemove
        | JsonArrayAppend
        | JsonArrayInsert
        | JsonMergePreserve
        | JsonMergePatch
        | JsonPretty
        | JsonStorageSize
        | JsonStorageFree
        | JsonSchemaValid
        | JsonSchemaValidationReport
        | JsonValue
        | MemberOf
        | CastJson => super::json_funcs::call(func, args)?,
        RegexpLike(_) | RegexpInstr | RegexpReplace | RegexpSubstr => {
            super::regex::call(func, args)?
        }
        Md5 | Sha1 | Sha2 | AesEncrypt | AesDecrypt | RandomBytes | Compress | Uncompress
        | UncompressedLength | StatementDigest | StatementDigestText | PasswordStrength | Uuid
        | UuidShort | UuidToBin | BinToUuid | IsUuid | InetAton | InetNtoa | Inet6Aton
        | Inet6Ntoa | IsIpv4 | IsIpv6 | IsIpv4Compat | IsIpv4Mapped | ToBase64 | FromBase64 => {
            super::crypto::call(func, args)?
        }
        Geo(geo) => super::geometry::call(geo, args)?,
        Now
        | UtcNow
        | SysDate
        | CurDate
        | UtcDate
        | CurTime
        | UtcTime
        | DateAdd { .. }
        | DateDiff
        | TimestampDiff(_)
        | Extract(_)
        | Date
        | Time
        | Timestamp
        | Year
        | Month
        | Day
        | Hour
        | Minute
        | Second
        | Microsecond
        | Quarter
        | DayName
        | MonthName
        | DayOfWeek
        | WeekDay
        | DayOfYear
        | Week
        | WeekOfYear
        | YearWeek
        | LastDay
        | ToDays
        | ToSeconds
        | FromDays
        | MakeDate
        | MakeTime
        | SecToTime
        | TimeToSec
        | AddTime { .. }
        | TimeDiff
        | PeriodAdd
        | PeriodDiff
        | UnixTimestamp
        | FromUnixtime
        | ConvertTz
        | DateFormat
        | TimeFormat
        | StrToDate
        | GetFormat => super::times::call(func, args)?,
        _ => super::strings::call(func, args)?,
    })
}

//! The running state of MySQL's own aggregates.

use std::sync::Arc;

use trixdb_core::{DbError, Decimal, RoundingStrategy, Value};

use super::convert::{Int, int_value};
use super::json::Json;
use super::{Class, Env, Level, Ty};

type Result<T> = std::result::Result<T, DbError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateKind {
    Sum,
    Avg,
    BitAnd,
    BitOr,
    BitXor,
    StdPop,
    StdSamp,
    VarPop,
    VarSamp,
    /// Arguments are single documents.
    JsonArray,
    /// Arguments are objects of one member.
    JsonObject,
    AnyValue,
    GroupConcat,
}

/// The type of `kind` over an argument of type `arg`.
pub fn result_type(kind: AggregateKind, arg: &Ty, env: &Env) -> Ty {
    use AggregateKind::*;
    let exact = arg.is_exact() || arg.is_temporal();
    match kind {
        Sum if exact => Ty::decimal(arg.digits().min(43) + 22, arg.exact_decimals()),
        Avg if exact => {
            let more = env.div_precision_increment;
            Ty::decimal(
                arg.digits() + u32::from(more),
                (arg.exact_decimals() + more).min(30),
            )
        }
        Sum | Avg | StdPop | StdSamp | VarPop | VarSamp => Ty::DOUBLE,
        BitAnd | BitOr | BitXor if arg.is_binary_text() => *arg,
        BitAnd | BitOr | BitXor => Ty::UINT,
        JsonArray | JsonObject => Ty::JSON,
        AnyValue => *arg,
        GroupConcat => {
            let len = u32::try_from(env.group_concat_max_len).unwrap_or(u32::MAX);
            let (collation, coercibility) = if arg.is_textual() {
                (arg.collation, arg.coercibility)
            } else {
                (env.connection_collation, super::coercibility::LITERAL)
            };
            Ty::text(len, collation, coercibility)
        }
    }
}

/// One group's value of one aggregate so far. NULL arguments do not reach it,
/// except for the JSON aggregates and `ANY_VALUE`.
#[derive(Debug)]
pub struct Accumulator {
    kind: AggregateKind,
    ty: Ty,
    env: Option<Arc<Env>>,
    count: u64,
    exact: Decimal,
    real: f64,
    /// Sum of squared distances from the mean, by Welford's method.
    spread: f64,
    bits: u64,
    bytes: Option<Vec<u8>>,
    items: Vec<Json>,
    members: Vec<(String, Json)>,
    first: Option<Value>,
}

impl Accumulator {
    pub fn new(kind: AggregateKind, ty: Ty, env: Option<Arc<Env>>) -> Self {
        Self {
            kind,
            ty,
            env,
            count: 0,
            exact: Decimal::ZERO,
            real: 0.0,
            spread: 0.0,
            bits: if kind == AggregateKind::BitAnd {
                u64::MAX
            } else {
                0
            },
            bytes: None,
            items: Vec::new(),
            members: Vec::new(),
            first: None,
        }
    }

    pub fn env(&self) -> &Env {
        self.env.as_deref().unwrap_or_else(|| Env::detached())
    }

    /// Whether NULL is a value to this aggregate.
    pub fn counts_null(kind: AggregateKind) -> bool {
        matches!(
            kind,
            AggregateKind::JsonArray | AggregateKind::JsonObject | AggregateKind::AnyValue
        )
    }

    fn overflow() -> DbError {
        super::error(1690, "DECIMAL value is out of range in 'sum'")
    }

    pub fn update(&mut self, value: &Value) -> Result<()> {
        use AggregateKind::*;
        match self.kind {
            Sum | Avg => {
                self.count += 1;
                match value {
                    Value::Float64(v) => self.real += v,
                    Value::Int64(v) if self.ty.class == Class::Double => self.real += *v as f64,
                    Value::Int64(v) => {
                        self.exact = self
                            .exact
                            .checked_add(Decimal::from(*v))
                            .ok_or_else(Self::overflow)?;
                    }
                    Value::Bool(v) => {
                        self.exact = self
                            .exact
                            .checked_add(Decimal::from(i64::from(*v)))
                            .ok_or_else(Self::overflow)?;
                    }
                    Value::Decimal(v) => {
                        self.exact = self.exact.checked_add(*v).ok_or_else(Self::overflow)?;
                    }
                    other => {
                        return Err(DbError::Internal(format!("{other:?} is no number to sum")));
                    }
                }
            }
            StdPop | StdSamp | VarPop | VarSamp => {
                let x = match value {
                    Value::Float64(v) => *v,
                    Value::Int64(v) => *v as f64,
                    Value::Decimal(v) => v.to_f64(),
                    Value::Bool(v) => f64::from(u8::from(*v)),
                    _ => 0.0,
                };
                self.count += 1;
                let delta = x - self.real;
                self.real += delta / self.count as f64;
                self.spread += delta * (x - self.real);
            }
            BitAnd | BitOr | BitXor => {
                if let Value::Bytes(bytes) = value {
                    let Some(known) = &mut self.bytes else {
                        self.bytes = Some(bytes.clone());
                        return Ok(());
                    };
                    if known.len() != bytes.len() {
                        return Err(super::error(
                            3513,
                            "Binary operands of bitwise operators must be of equal length",
                        ));
                    }
                    for (a, b) in known.iter_mut().zip(bytes) {
                        match self.kind {
                            BitAnd => *a &= b,
                            BitOr => *a |= b,
                            _ => *a ^= b,
                        }
                    }
                    return Ok(());
                }
                let bits = match value {
                    Value::Int64(v) => *v as u64,
                    Value::Decimal(v) => v.to_u64().unwrap_or(0),
                    _ => 0,
                };
                match self.kind {
                    BitAnd => self.bits &= bits,
                    BitOr => self.bits |= bits,
                    _ => self.bits ^= bits,
                }
            }
            JsonArray | JsonObject => {
                self.count += 1;
                let json = match value {
                    Value::Varchar(text) => Json::parse(text)
                        .map_err(|e| super::json::invalid_document(1, "json", &e))?,
                    _ => Json::Null,
                };
                match json {
                    Json::Object(members) if self.kind == JsonObject => {
                        self.members.extend(members);
                    }
                    json => self.items.push(json),
                }
            }
            AnyValue => {
                self.first.get_or_insert_with(|| value.clone());
            }
            GroupConcat => {}
        }
        Ok(())
    }

    pub fn finish(&self) -> Result<Value> {
        use AggregateKind::*;
        Ok(match self.kind {
            _ if self.count == 0 && matches!(self.kind, Sum | Avg | JsonArray | JsonObject) => {
                Value::Null
            }
            Sum if self.ty.class == Class::Double => finite(self.real)?,
            Sum => Value::Decimal(self.exact),
            Avg if self.ty.class == Class::Double => finite(self.real / self.count as f64)?,
            Avg => {
                let value = self
                    .exact
                    .checked_div(Decimal::from(self.count))
                    .ok_or_else(Self::overflow)?;
                Value::Decimal(
                    value
                        .round_to_scale(
                            i32::from(self.ty.dec),
                            RoundingStrategy::MidpointAwayFromZero,
                        )
                        .unwrap_or(value),
                )
            }
            StdPop | VarPop if self.count == 0 => Value::Null,
            StdSamp | VarSamp if self.count < 2 => Value::Null,
            StdPop => finite((self.spread / self.count as f64).sqrt())?,
            VarPop => finite(self.spread / self.count as f64)?,
            StdSamp => finite((self.spread / (self.count - 1) as f64).sqrt())?,
            VarSamp => finite(self.spread / (self.count - 1) as f64)?,
            BitAnd | BitOr | BitXor => match &self.bytes {
                Some(bytes) => Value::Bytes(bytes.clone()),
                None if self.ty.is_binary_text() => {
                    let fill = if self.kind == BitAnd { 0xFF } else { 0 };
                    Value::Bytes(vec![fill; self.ty.len.min(512) as usize])
                }
                None => int_value(Int::from(self.bits)),
            },
            JsonArray => Value::Varchar(Json::Array(self.items.clone()).to_string()),
            JsonObject => Value::Varchar(Json::object(self.members.clone()).to_string()),
            AnyValue => self.first.clone().unwrap_or(Value::Null),
            GroupConcat => Value::Null,
        })
    }

    /// The text of `GROUP_CONCAT` over parts already in order.
    pub fn joined(&self, parts: &[&Value], separator: &str) -> Result<Value> {
        if parts.is_empty() {
            return Ok(Value::Null);
        }
        let env = self.env();
        let limit = usize::try_from(env.group_concat_max_len).unwrap_or(usize::MAX);
        let binary = self.ty.is_binary_text();
        let mut out = Vec::new();
        for (at, part) in parts.iter().enumerate() {
            if at > 0 {
                out.extend(separator.as_bytes());
            }
            match part {
                Value::Varchar(text) => out.extend(text.as_bytes()),
                Value::Bytes(bytes) => out.extend(bytes),
                _ => {}
            }
            if out.len() > limit {
                let mut cut = limit;
                // A character is kept whole: its later bytes are 10xxxxxx.
                while !binary && cut > 0 && out[cut] & 0xC0 == 0x80 {
                    cut -= 1;
                }
                out.truncate(cut);
                env.note(
                    Level::Warning,
                    1260,
                    format!("Row {} was cut by GROUP_CONCAT()", at + 1),
                );
                break;
            }
        }
        Ok(if binary {
            Value::Bytes(out)
        } else {
            Value::Varchar(String::from_utf8_lossy(&out).into_owned())
        })
    }
}

fn finite(value: f64) -> Result<Value> {
    if value.is_finite() {
        Ok(Value::Float64(value))
    } else {
        Err(super::error(1690, "DOUBLE value is out of range in 'sum'"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(kind: AggregateKind, values: &[i64]) -> Value {
        let ty = result_type(kind, &Ty::int(11), Env::detached());
        let mut state = Accumulator::new(kind, ty, None);
        for value in values {
            state.update(&Value::Int64(*value)).unwrap();
        }
        state.finish().unwrap()
    }

    #[test]
    fn empty_groups() {
        assert_eq!(run(AggregateKind::Sum, &[]), Value::Null);
        assert_eq!(run(AggregateKind::BitOr, &[]), Value::Int64(0));
        assert_eq!(
            run(AggregateKind::BitAnd, &[]),
            Value::Decimal(Decimal::from(u64::MAX))
        );
        assert_eq!(run(AggregateKind::StdPop, &[]), Value::Null);
        assert_eq!(run(AggregateKind::VarSamp, &[1]), Value::Null);
    }

    #[test]
    fn spreads() {
        assert_eq!(
            run(AggregateKind::VarPop, &[1, 2, 3, 4]),
            Value::Float64(1.25)
        );
        assert_eq!(
            run(AggregateKind::StdPop, &[2, 4, 4, 4, 5, 5, 7, 9]),
            Value::Float64(2.0)
        );
        assert_eq!(
            run(AggregateKind::Avg, &[1, 2]),
            Value::Decimal("1.5".parse().unwrap())
        );
    }
}

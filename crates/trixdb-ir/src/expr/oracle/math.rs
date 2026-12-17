//! Transcendental functions over exact decimals.
//!
//! Values are big integers scaled by `10^WORK`, which leaves more than twenty
//! guard digits beyond the forty a `NUMBER` holds.

use std::sync::LazyLock;

use num_bigint::{BigInt, Sign};
use trixdb_core::{DbError, Decimal, FunctionFault, NumberError, Value};

use crate::value::{NumericOp, number_value, numeric_binary};

const WORK: u32 = 70;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MathFunc {
    Exp,
    Ln,
    /// `LOG(base, n)`.
    Log,
    Sqrt,
    Power,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Sinh,
    Cosh,
    Tanh,
}

fn one() -> BigInt {
    BigInt::from(10u8).pow(WORK)
}

fn mul(a: &BigInt, b: &BigInt) -> BigInt {
    a * b / one()
}

fn div(a: &BigInt, b: &BigInt) -> BigInt {
    a * one() / b
}

fn fixed(number: Decimal) -> BigInt {
    let (negative, coefficient, exp) = number.parts();
    let digits: BigInt = coefficient.to_string().parse().expect("decimal digits");
    let shift = exp + WORK as i32;
    let power = BigInt::from(10u8).pow(shift.unsigned_abs());
    let scaled = if shift >= 0 {
        digits * power
    } else {
        digits / power
    };
    if negative { -scaled } else { scaled }
}

fn overflow() -> DbError {
    DbError::NumericOverflow {
        operation: "numeric function".into(),
    }
}

/// `value * 10^(exp - WORK)` as a `NUMBER`.
fn number(value: &BigInt, exp: i32) -> Result<Value, DbError> {
    let text = format!("{value}e{}", i64::from(exp) - i64::from(WORK));
    match Decimal::parse_rounding(&text) {
        Ok(value) => Ok(number_value(value)),
        Err(NumberError::Range) if exp < 0 => Ok(Value::Int64(0)),
        Err(_) => Err(overflow()),
    }
}

fn out_of_range(value: Decimal) -> DbError {
    DbError::Function(FunctionFault::ArgumentValue(value.to_string()))
}

/// `e^x` for a small `x`: the sum of `x^k / k!`.
fn exp_series(x: &BigInt) -> BigInt {
    // Halving eight times keeps the series short.
    let small = x >> 8;
    let mut sum = one();
    let mut term = one();
    let mut k = 1u32;
    loop {
        term = mul(&term, &small) / k;
        if term.sign() == Sign::NoSign {
            break;
        }
        sum += &term;
        k += 1;
    }
    for _ in 0..8 {
        sum = mul(&sum, &sum);
    }
    sum
}

/// `ln x` for `0.1 <= x <= 10`, by Halley steps from the `f64` estimate.
fn ln_near_one(x: &BigInt) -> BigInt {
    let estimate = format!("{x}e-{WORK}").parse::<f64>().unwrap_or(1.0).ln();
    let mut y = fixed(Decimal::parse_rounding(&format!("{estimate:e}")).unwrap_or_default());
    for _ in 0..3 {
        let e = exp_series(&y);
        y += div(&((x - &e) * 2), &(x + &e));
    }
    y
}

static LN10: LazyLock<BigInt> = LazyLock::new(|| ln_near_one(&(one() * 10)));
/// Machin's formula.
static PI: LazyLock<BigInt> = LazyLock::new(|| (atan(&(one() / 5)) * 4 - atan(&(one() / 239))) * 4);

/// `e^x` as a scaled value and a decimal exponent.
fn exp(x: &BigInt) -> Result<(BigInt, i32), DbError> {
    let tens = x / &*LN10;
    let Ok(exponent) = i32::try_from(&tens) else {
        return if x.sign() == Sign::Minus {
            Ok((BigInt::from(0), 0))
        } else {
            Err(overflow())
        };
    };
    Ok((exp_series(&(x - &*LN10 * &tens)), exponent))
}

fn ln(x: Decimal) -> BigInt {
    // Scale the value into [0.1, 1) and add the decimal exponent back.
    let (_, coefficient, _) = x.parts();
    let digits = coefficient.to_string();
    let power = BigInt::from(10u8).pow(WORK - digits.len() as u32);
    let mantissa = digits.parse::<BigInt>().expect("decimal digits") * power;
    ln_near_one(&mantissa) + &*LN10 * x.adjusted()
}

fn sqrt(x: &BigInt) -> BigInt {
    (x * one()).sqrt()
}

/// `sin` and `cos`, after reducing the angle to `(-pi, pi)`.
fn sin_cos(x: &BigInt) -> (BigInt, BigInt) {
    let turn = &*PI * 2;
    let mut angle = x % &turn;
    if angle > *PI {
        angle -= &turn;
    } else if angle < -&*PI {
        angle += &turn;
    }
    let square = mul(&angle, &angle);
    let series = |first: BigInt, start: u32| {
        let mut sum = first.clone();
        let mut term = first;
        let mut k = start;
        loop {
            term = -(mul(&term, &square) / (k * (k + 1)));
            if term.sign() == Sign::NoSign {
                return sum;
            }
            sum += &term;
            k += 2;
        }
    };
    (series(angle.clone(), 2), series(one(), 1))
}

fn atan(x: &BigInt) -> BigInt {
    // atan x = 2 atan(x / (1 + sqrt(1 + x^2))) until the argument is small.
    let mut value = x.clone();
    let mut doublings = 0;
    let small: BigInt = one() / 10;
    while value.magnitude() > small.magnitude() {
        value = div(&value, &(one() + sqrt(&(one() + mul(&value, &value)))));
        doublings += 1;
    }
    let square = mul(&value, &value);
    let mut power = value.clone();
    let mut sum = value;
    let mut k = 3;
    loop {
        power = -mul(&power, &square);
        let term: BigInt = &power / k;
        if term.sign() == Sign::NoSign {
            break;
        }
        sum += term;
        k += 2;
    }
    sum << doublings
}

fn atan2(y: &BigInt, x: &BigInt) -> BigInt {
    match x.sign() {
        Sign::Plus => atan(&div(y, x)),
        Sign::Minus if y.sign() == Sign::Minus => atan(&div(y, x)) - &*PI,
        Sign::Minus => atan(&div(y, x)) + &*PI,
        Sign::NoSign if y.sign() == Sign::Minus => &*PI / -2,
        Sign::NoSign => &*PI / 2,
    }
}

fn float(func: MathFunc, a: f64, b: f64) -> f64 {
    match func {
        MathFunc::Exp => a.exp(),
        MathFunc::Ln => a.ln(),
        MathFunc::Log => b.ln() / a.ln(),
        MathFunc::Sqrt => a.sqrt(),
        MathFunc::Power => a.powf(b),
        MathFunc::Sin => a.sin(),
        MathFunc::Cos => a.cos(),
        MathFunc::Tan => a.tan(),
        MathFunc::Asin => a.asin(),
        MathFunc::Acos => a.acos(),
        MathFunc::Atan => a.atan(),
        MathFunc::Atan2 => a.atan2(b),
        MathFunc::Sinh => a.sinh(),
        MathFunc::Cosh => a.cosh(),
        MathFunc::Tanh => a.tanh(),
    }
}

/// Evaluate over numbers that are not NULL. One binary operand makes the whole
/// computation binary.
pub(super) fn eval(func: MathFunc, values: &[Value]) -> Result<Value, DbError> {
    if values.iter().any(|v| matches!(v, Value::Float64(_))) {
        let a = super::double(&values[0])?;
        let b = values.get(1).map(super::double).transpose()?.unwrap_or(0.0);
        return Ok(Value::Float64(float(func, a, b)));
    }
    let a = super::decimal(&values[0])?;
    let b = values
        .get(1)
        .map(super::decimal)
        .transpose()?
        .unwrap_or_default();
    let positive = |value: Decimal| {
        if value.is_zero() || value.is_sign_negative() {
            Err(out_of_range(value))
        } else {
            Ok(value)
        }
    };
    match func {
        MathFunc::Exp => {
            let (value, exponent) = exp(&fixed(a))?;
            number(&value, exponent)
        }
        MathFunc::Ln => number(&ln(positive(a)?), 0),
        MathFunc::Log => {
            let base = positive(a)?;
            if base == Decimal::ONE {
                return Err(out_of_range(base));
            }
            number(&div(&ln(positive(b)?), &ln(base)), 0)
        }
        MathFunc::Sqrt => {
            if a.is_sign_negative() {
                return Err(out_of_range(a));
            }
            // Move an even number of digits so that the root keeps them all.
            let half = a.adjusted().div_euclid(2);
            let (_, coefficient, exp) = a.parts();
            let scaled = Decimal::try_from_parts(false, coefficient, exp - 2 * half)
                .map_err(|_| overflow())?;
            number(&sqrt(&fixed(scaled)), half)
        }
        MathFunc::Power => power(a, b),
        MathFunc::Sin => number(&sin_cos(&fixed(a)).0, 0),
        MathFunc::Cos => number(&sin_cos(&fixed(a)).1, 0),
        MathFunc::Tan => {
            let (sin, cos) = sin_cos(&fixed(a));
            if cos.sign() == Sign::NoSign {
                return Err(overflow());
            }
            number(&div(&sin, &cos), 0)
        }
        MathFunc::Asin | MathFunc::Acos => {
            if a.abs() > Decimal::ONE {
                return Err(out_of_range(a));
            }
            let x = fixed(a);
            let other = sqrt(&(one() - mul(&x, &x)));
            let angle = if func == MathFunc::Asin {
                atan2(&x, &other)
            } else {
                atan2(&other, &x)
            };
            number(&angle, 0)
        }
        MathFunc::Atan => number(&atan(&fixed(a)), 0),
        MathFunc::Atan2 => {
            if a.is_zero() && b.is_zero() {
                return Err(overflow());
            }
            number(&atan2(&fixed(a), &fixed(b)), 0)
        }
        MathFunc::Sinh | MathFunc::Cosh | MathFunc::Tanh => {
            if a.abs() > Decimal::from(100) {
                if func == MathFunc::Tanh {
                    return Ok(Value::Int64(if a.is_sign_negative() { -1 } else { 1 }));
                }
                // The other exponential lies below every kept digit.
                let (value, exponent) = exp(&fixed(a.abs()))?;
                let half: BigInt = value / 2;
                let negative = func == MathFunc::Sinh && a.is_sign_negative();
                return number(&if negative { -half } else { half }, exponent);
            }
            let up = exp_series(&fixed(a));
            let down = div(&one(), &up);
            match func {
                MathFunc::Sinh => number(&((up - down) / 2), 0),
                MathFunc::Cosh => number(&((up + down) / 2), 0),
                _ => number(&div(&(&up - &down), &(up + down)), 0),
            }
        }
    }
}

fn power(base: Decimal, exponent: Decimal) -> Result<Value, DbError> {
    if exponent.is_zero() {
        return Ok(Value::Int64(1));
    }
    if base.is_zero() {
        return if exponent.is_sign_negative() {
            Err(overflow())
        } else {
            Ok(Value::Int64(0))
        };
    }
    if let Some(times) = exponent.to_i64()
        && times.unsigned_abs() <= 1 << 20
    {
        // Square and multiply in exact arithmetic.
        let mut result = Decimal::ONE;
        let mut square = base;
        let mut left = times.unsigned_abs();
        loop {
            if left & 1 == 1 {
                result = result.checked_mul(square).ok_or_else(overflow)?;
            }
            left >>= 1;
            if left == 0 {
                break;
            }
            square = square.checked_mul(square).ok_or_else(overflow)?;
        }
        return if times < 0 {
            numeric_binary(&Value::Int64(1), &Value::Decimal(result), NumericOp::Div)
        } else {
            Ok(number_value(result))
        };
    }
    if base.is_sign_negative() {
        return if exponent.is_integer() {
            Err(overflow())
        } else {
            Err(out_of_range(base))
        };
    }
    let (value, tens) = exp(&mul(&ln(base), &fixed(exponent)))?;
    number(&value, tens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(func: MathFunc, args: &[&str], expected: &str) {
        let values: Vec<Value> = args
            .iter()
            .map(|text| Value::Decimal(text.parse().unwrap()))
            .collect();
        let got = match eval(func, &values).unwrap() {
            Value::Int64(v) => v.to_string(),
            Value::Decimal(v) => v.to_string(),
            other => panic!("{other:?}"),
        };
        assert_eq!(got, expected, "{func:?} {args:?}");
    }

    // Digits from `DUMP` of the same calls on Oracle 23 Free.
    #[test]
    fn results_carry_every_digit_of_a_number() {
        check(
            MathFunc::Exp,
            &["1"],
            "2.71828182845904523536028747135266249776",
        );
        check(
            MathFunc::Ln,
            &["10"],
            "2.3025850929940456840179914546843642076",
        );
        check(
            MathFunc::Sqrt,
            &["2"],
            "1.41421356237309504880168872420969807857",
        );
        check(MathFunc::Power, &["3", "50"], "717897987691852588770249");
        check(MathFunc::Power, &["2", "-1"], "0.5");
        check(MathFunc::Sqrt, &["16"], "4");
        check(MathFunc::Sqrt, &["1e-40"], "0.00000000000000000001");
        check(MathFunc::Log, &["2", "8"], "3");
        check(MathFunc::Sin, &["0"], "0");
        check(
            MathFunc::Atan2,
            &["0", "-1"],
            "3.1415926535897932384626433832795028842",
        );
    }

    #[test]
    fn domains_are_refused() {
        let number = |text: &str| Value::Decimal(text.parse().unwrap());
        assert!(eval(MathFunc::Ln, &[number("0")]).is_err());
        assert!(eval(MathFunc::Sqrt, &[number("-1")]).is_err());
        assert!(eval(MathFunc::Acos, &[number("2")]).is_err());
        assert!(eval(MathFunc::Exp, &[number("1000")]).is_err());
        assert!(eval(MathFunc::Power, &[number("0"), number("-1")]).is_err());
    }
}

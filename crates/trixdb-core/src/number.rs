//! Exact decimal numbers with Oracle `NUMBER` semantics.
//!
//! A [`Number`] is `coefficient * 10^exponent` with at most
//! [`MAX_DIGITS`] (38) significant digits and a magnitude in
//! `1E-130 <= |x| < 1E126`, Oracle's `NUMBER` domain. The value is always
//! canonical (no trailing zeros in the coefficient; zero has exponent zero),
//! so equality and hashing are representation equality. Like Oracle, the value
//! carries no scale: `1.50` and `1.5` are the same number, and fixed-scale
//! rendering is a property of the column, not of the value.
//!
//! Arithmetic is exact up to 38 significant digits and rounds half away from
//! zero beyond that. Parsing never rounds: input carrying more than 38
//! significant digits is rejected. Oracle itself keeps up to 40 digits in
//! some positions; that difference is a documented boundary.
//!
//! The representation is private on purpose. Everything up to 38 digits,
//! including the whole `u64`/`i64` range and MySQL `DECIMAL(38, s)`, fits in
//! the inline 24-byte form; a wider MySQL `DECIMAL(65, s)` would need a second
//! private representation and no API change.
//!
//! The method names follow `rust_decimal::Decimal`, which this type replaced.

use std::cmp::Ordering;
use std::fmt;
use std::ops::{Add, Div, Mul, MulAssign, Neg, Rem, Sub};
use std::str::FromStr;

/// Significant decimal digits a [`Number`] holds.
pub const MAX_DIGITS: u32 = 38;
/// `|x| < 10^MAX_ADJUSTED`.
const MAX_ADJUSTED: i32 = 126;
/// `|x| >= 10^(MIN_ADJUSTED - 1)`, i.e. `1E-130`.
const MIN_ADJUSTED: i32 = -129;

/// Exact Oracle `NUMBER` value.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Number {
    lo: u64,
    hi: u64,
    exp: i16,
    neg: bool,
}

/// How digits beyond the requested position are discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundingStrategy {
    /// Oracle `ROUND`: halves move away from zero.
    MidpointAwayFromZero,
    /// Oracle `TRUNC`.
    ToZero,
    /// Toward negative infinity.
    ToNegativeInfinity,
    /// Toward positive infinity.
    ToPositiveInfinity,
}

/// A text or float that has no exact [`Number`] value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberError {
    Invalid,
    /// More than [`MAX_DIGITS`] significant digits.
    Precision,
    /// Magnitude outside the `NUMBER` domain.
    Range,
}

impl fmt::Display for NumberError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Invalid => "invalid number",
            Self::Precision => "number has more than 38 significant digits",
            Self::Range => "numeric overflow",
        })
    }
}

impl std::error::Error for NumberError {}

fn digit_count(value: u128) -> u32 {
    if value == 0 { 0 } else { value.ilog10() + 1 }
}

fn pow10(exp: u32) -> u128 {
    10u128.pow(exp)
}

impl Number {
    pub const ZERO: Self = Self::raw(false, 0, 0);
    pub const ONE: Self = Self::raw(false, 1, 0);
    pub const TEN: Self = Self::raw(false, 1, 1);

    const fn raw(neg: bool, coefficient: u128, exp: i16) -> Self {
        Self {
            lo: coefficient as u64,
            hi: (coefficient >> 64) as u64,
            exp,
            neg,
        }
    }

    fn coefficient(&self) -> u128 {
        (u128::from(self.hi) << 64) | u128::from(self.lo)
    }

    /// Power-of-ten position just above a nonzero value:
    /// `10^(adjusted-1) <= |x| < 10^adjusted`.
    #[must_use]
    pub fn adjusted(&self) -> i32 {
        digit_count(self.coefficient()) as i32 + i32::from(self.exp)
    }

    /// Canonicalize a coefficient that already fits `MAX_DIGITS`.
    fn canonical(neg: bool, mut coefficient: u128, mut exp: i32) -> Option<Self> {
        if coefficient == 0 {
            return Some(Self::ZERO);
        }
        while coefficient.is_multiple_of(10) {
            coefficient /= 10;
            exp = exp.checked_add(1)?;
        }
        let adjusted = i32::try_from(digit_count(coefficient))
            .ok()?
            .checked_add(exp)?;
        if adjusted > MAX_ADJUSTED {
            return None;
        }
        if adjusted < MIN_ADJUSTED {
            // Oracle underflows to zero.
            return Some(Self::ZERO);
        }
        Some(Self::raw(neg, coefficient, exp as i16))
    }

    /// Canonicalize a wide intermediate, rounding half away from zero to
    /// `MAX_DIGITS`.
    fn from_wide(neg: bool, mut wide: U256, mut exp: i32) -> Option<Self> {
        let limit = U256::from_u128(pow10(MAX_DIGITS));
        let mut last_dropped = 0;
        while wide >= limit {
            last_dropped = wide.div_rem_small(10);
            exp = exp.checked_add(1)?;
        }
        let mut coefficient = wide.low_u128();
        if last_dropped >= 5 {
            coefficient += 1;
            if coefficient == pow10(MAX_DIGITS) {
                coefficient /= 10;
                exp = exp.checked_add(1)?;
            }
        }
        Self::canonical(neg, coefficient, exp)
    }

    /// `mantissa * 10^-scale`.
    ///
    /// # Panics
    /// When the result has no exact representation; for literals and tests.
    #[must_use]
    pub fn new(mantissa: i64, scale: u32) -> Self {
        Self::from_i128_with_scale(i128::from(mantissa), scale)
    }

    /// `mantissa * 10^-scale`.
    ///
    /// # Panics
    /// When the result has no exact representation.
    #[must_use]
    pub fn from_i128_with_scale(mantissa: i128, scale: u32) -> Self {
        Self::try_from_parts(mantissa < 0, mantissa.unsigned_abs(), -(scale as i32))
            .expect("number outside the NUMBER domain")
    }

    /// Exact `(-1)^neg * coefficient * 10^exp`, without rounding.
    pub fn try_from_parts(
        neg: bool,
        mut coefficient: u128,
        mut exp: i32,
    ) -> Result<Self, NumberError> {
        while coefficient != 0 && coefficient.is_multiple_of(10) {
            coefficient /= 10;
            exp += 1;
        }
        if digit_count(coefficient) > MAX_DIGITS {
            return Err(NumberError::Precision);
        }
        Self::canonical(neg, coefficient, exp).ok_or(NumberError::Range)
    }

    /// Sign, coefficient and power of ten in canonical form.
    #[must_use]
    pub fn parts(&self) -> (bool, u128, i32) {
        (self.neg, self.coefficient(), i32::from(self.exp))
    }

    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.lo == 0 && self.hi == 0
    }

    #[must_use]
    pub fn is_sign_negative(&self) -> bool {
        self.neg
    }

    #[must_use]
    pub fn is_integer(&self) -> bool {
        self.exp >= 0
    }

    /// Fraction digits of the canonical value.
    #[must_use]
    pub fn scale(&self) -> u32 {
        u32::from(self.exp.min(0).unsigned_abs())
    }

    /// Values are always canonical; kept for call-site compatibility.
    #[must_use]
    pub fn normalize(&self) -> Self {
        *self
    }

    /// The signed integer value when integral and within `i64`: the small
    /// fast form.
    #[must_use]
    pub fn to_i64(&self) -> Option<i64> {
        self.to_i128().and_then(|v| i64::try_from(v).ok())
    }

    /// The value as `u64` when it is a whole number in its range.
    #[must_use]
    pub fn to_u64(&self) -> Option<u64> {
        self.to_i128().and_then(|value| u64::try_from(value).ok())
    }

    /// The signed integer value when integral and within `i128`.
    #[must_use]
    pub fn to_i128(&self) -> Option<i128> {
        let exp = u32::try_from(self.exp).ok()?;
        let magnitude = self.coefficient().checked_mul(10u128.checked_pow(exp)?)?;
        let magnitude = i128::try_from(magnitude).ok()?;
        Some(if self.neg { -magnitude } else { magnitude })
    }

    /// Nearest `f64`.
    #[must_use]
    pub fn to_f64(&self) -> f64 {
        let coefficient = self.coefficient();
        let magnitude = if coefficient < (1 << 53) && self.exp.unsigned_abs() <= 22 {
            // Both operands are exact, so one operation rounds correctly.
            let power = 10f64.powi(i32::from(self.exp.unsigned_abs()));
            if self.exp < 0 {
                coefficient as f64 / power
            } else {
                coefficient as f64 * power
            }
        } else {
            format!("{coefficient}e{}", self.exp)
                .parse()
                .unwrap_or(f64::INFINITY)
        };
        if self.neg { -magnitude } else { magnitude }
    }

    /// Discard everything below `10^-scale`; a negative `scale` works left of
    /// the decimal point. `None` when rounding up overflows the domain.
    #[must_use]
    pub fn round_to_scale(&self, scale: i32, strategy: RoundingStrategy) -> Option<Self> {
        let exp = i32::from(self.exp);
        let target = scale.saturating_neg();
        if self.is_zero() || exp >= target {
            return Some(*self);
        }
        let drop = (i64::from(target) - i64::from(exp)).min(i64::from(MAX_DIGITS) + 1) as u32;
        let coefficient = self.coefficient();
        // `drop > MAX_DIGITS` means every digit is below the target position
        // and the discarded fraction is below one half.
        let (mut kept, up_half) = if drop > MAX_DIGITS {
            (0, false)
        } else {
            let divisor = pow10(drop);
            let remainder = coefficient % divisor;
            (coefficient / divisor, remainder >= divisor / 2)
        };
        // Canonical form: `exp < target` implies a nonzero discarded part.
        let away = match strategy {
            RoundingStrategy::MidpointAwayFromZero => up_half,
            RoundingStrategy::ToZero => false,
            RoundingStrategy::ToNegativeInfinity => self.neg,
            RoundingStrategy::ToPositiveInfinity => !self.neg,
        };
        if away {
            kept += 1;
        }
        Self::from_wide(self.neg, U256::from_u128(kept), target)
    }

    /// [`Self::round_to_scale`] for fraction digits.
    ///
    /// # Panics
    /// Never for a non-negative position: a fraction cannot round out of range.
    #[must_use]
    pub fn round_dp_with_strategy(&self, places: u32, strategy: RoundingStrategy) -> Self {
        let places = i32::try_from(places).unwrap_or(i32::MAX);
        self.round_to_scale(places, strategy).unwrap_or(*self)
    }

    fn integral(&self, strategy: RoundingStrategy) -> Self {
        self.round_dp_with_strategy(0, strategy)
    }

    #[must_use]
    pub fn trunc(&self) -> Self {
        self.integral(RoundingStrategy::ToZero)
    }

    #[must_use]
    pub fn floor(&self) -> Self {
        self.integral(RoundingStrategy::ToNegativeInfinity)
    }

    #[must_use]
    pub fn ceil(&self) -> Self {
        self.integral(RoundingStrategy::ToPositiveInfinity)
    }

    #[must_use]
    pub fn fract(&self) -> Self {
        // Exact: the difference has no more digits than the value.
        self.checked_sub(self.trunc()).unwrap_or(Self::ZERO)
    }

    #[must_use]
    pub fn abs(&self) -> Self {
        Self {
            neg: false,
            ..*self
        }
    }

    fn negated(mut self) -> Self {
        if !self.is_zero() {
            self.neg = !self.neg;
        }
        self
    }

    #[must_use]
    pub fn checked_add(self, other: Self) -> Option<Self> {
        if other.is_zero() {
            return Some(self);
        }
        if self.is_zero() {
            return Some(other);
        }
        // Small form: equal exponents add as machine integers.
        if self.exp == other.exp && self.hi < (1 << 62) && other.hi < (1 << 62) {
            let signed = |n: &Self| {
                let magnitude = n.coefficient() as i128;
                if n.neg { -magnitude } else { magnitude }
            };
            if let Some(sum) = signed(&self).checked_add(signed(&other)) {
                return Self::from_wide(
                    sum < 0,
                    U256::from_u128(sum.unsigned_abs()),
                    i32::from(self.exp),
                );
            }
        }
        let (big, small) = if self.adjusted() >= other.adjusted() {
            (self, other)
        } else {
            (other, self)
        };
        // The smaller operand lies entirely below the last kept digit.
        if big.adjusted() - small.adjusted() > MAX_DIGITS as i32 + 1 {
            return Some(big);
        }
        let exp = big.exp.min(small.exp);
        let mut a = U256::from_u128(big.coefficient());
        a.mul_pow10(u32::from((big.exp - exp).unsigned_abs()));
        let mut b = U256::from_u128(small.coefficient());
        b.mul_pow10(u32::from((small.exp - exp).unsigned_abs()));
        let (neg, magnitude) = if big.neg == small.neg {
            a.add(&b);
            (big.neg, a)
        } else if a >= b {
            a.sub(&b);
            (big.neg, a)
        } else {
            b.sub(&a);
            (small.neg, b)
        };
        Self::from_wide(neg, magnitude, i32::from(exp))
    }

    #[must_use]
    pub fn checked_sub(self, other: Self) -> Option<Self> {
        self.checked_add(other.negated())
    }

    #[must_use]
    pub fn checked_mul(self, other: Self) -> Option<Self> {
        Self::from_wide(
            self.neg != other.neg,
            U256::product(self.coefficient(), other.coefficient()),
            i32::from(self.exp) + i32::from(other.exp),
        )
    }

    /// Quotient to 38 significant digits; `None` on overflow or zero divisor.
    #[must_use]
    pub fn checked_div(self, other: Self) -> Option<Self> {
        if other.is_zero() {
            return None;
        }
        if self.is_zero() {
            return Some(Self::ZERO);
        }
        let dividend = self.coefficient();
        let divisor = other.coefficient();
        // At least one guard digit beyond the 38 kept.
        let shift = MAX_DIGITS + 1 + digit_count(divisor) - digit_count(dividend);
        let mut wide = U256::from_u128(dividend);
        wide.mul_pow10(shift);
        wide.div_rem(divisor);
        Self::from_wide(
            self.neg != other.neg,
            wide,
            i32::from(self.exp) - i32::from(other.exp) - shift as i32,
        )
    }

    /// Exact remainder with the sign of the dividend; `None` on zero divisor.
    #[must_use]
    pub fn checked_rem(self, other: Self) -> Option<Self> {
        if other.is_zero() {
            return None;
        }
        let (a, b) = (self.coefficient(), other.coefficient());
        let shift = i32::from(self.exp) - i32::from(other.exp);
        if shift >= 0 {
            let mut remainder = a % b;
            for _ in 0..shift {
                let mut wide = U256::product(remainder, 10);
                remainder = wide.div_rem(b);
            }
            return Self::canonical(self.neg, remainder, i32::from(other.exp));
        }
        let shift = shift.unsigned_abs();
        match 10u128
            .checked_pow(shift)
            .and_then(|power| b.checked_mul(power))
        {
            Some(divisor) => Self::canonical(self.neg, a % divisor, i32::from(self.exp)),
            // The divisor exceeds every 38-digit dividend.
            None => Some(self),
        }
    }
}

impl Default for Number {
    fn default() -> Self {
        Self::ZERO
    }
}

impl Ord for Number {
    fn cmp(&self, other: &Self) -> Ordering {
        let sign = |n: &Self| match (n.is_zero(), n.neg) {
            (true, _) => 0i8,
            (false, false) => 1,
            (false, true) => -1,
        };
        let (a, b) = (sign(self), sign(other));
        if a != b || a == 0 {
            return a.cmp(&b);
        }
        let magnitude = self.adjusted().cmp(&other.adjusted()).then_with(|| {
            // Same leading position: align both coefficients to 38 digits.
            let align = |n: &Self| {
                let c = n.coefficient();
                c * pow10(MAX_DIGITS - digit_count(c))
            };
            align(self).cmp(&align(other))
        });
        if a < 0 {
            magnitude.reverse()
        } else {
            magnitude
        }
    }
}

impl PartialOrd for Number {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

macro_rules! from_integer {
    ($($ty:ty),*) => {$(
        impl From<$ty> for Number {
            fn from(value: $ty) -> Self {
                // At most 20 digits: always representable.
                Self::from_i128_with_scale(i128::from(value), 0)
            }
        }
    )*};
}
from_integer!(i8, i16, i32, i64, u8, u16, u32, u64);

impl TryFrom<f64> for Number {
    type Error = NumberError;

    /// An integral double converts exactly; a fractional one takes the
    /// shortest decimal that round-trips it.
    fn try_from(value: f64) -> Result<Self, NumberError> {
        if !value.is_finite() {
            return Err(NumberError::Invalid);
        }
        // Below 1e38 an integral double is an exact `i128`.
        if value.fract() == 0.0 && value.abs() < 1e38 {
            let integer = value as i128;
            if let Ok(exact) = Self::try_from_parts(integer < 0, integer.unsigned_abs(), 0) {
                return Ok(exact);
            }
        }
        format!("{value:e}").parse()
    }
}

impl FromStr for Number {
    type Err = NumberError;

    /// Exact parse of `[+-]digits[.digits][(e|E)[+-]digits]`.
    fn from_str(text: &str) -> Result<Self, NumberError> {
        let bytes = text.as_bytes();
        let neg = bytes.first() == Some(&b'-');
        let mut pos = usize::from(neg || bytes.first() == Some(&b'+'));
        let mut coefficient = 0u128;
        let mut digits = 0u32;
        // Zeros seen since the last nonzero digit, not yet in `coefficient`.
        let mut zeros = 0i64;
        let mut fraction = 0i64;
        let mut seen_digit = false;
        let mut seen_point = false;
        let mut too_precise = false;
        while let Some(&byte) = bytes.get(pos) {
            match byte {
                b'0'..=b'9' => {
                    seen_digit = true;
                    fraction += i64::from(seen_point);
                    if byte == b'0' {
                        zeros += 1;
                    } else if coefficient == 0 {
                        coefficient = u128::from(byte - b'0');
                        digits = 1;
                        zeros = 0;
                    } else if i64::from(digits) + zeros + 1 > i64::from(MAX_DIGITS) {
                        too_precise = true;
                    } else {
                        let step = zeros as u32 + 1;
                        coefficient = coefficient * pow10(step) + u128::from(byte - b'0');
                        digits += step;
                        zeros = 0;
                    }
                }
                b'.' if !seen_point => seen_point = true,
                _ => break,
            }
            pos += 1;
        }
        if !seen_digit {
            return Err(NumberError::Invalid);
        }
        let mut exponent = 0i64;
        if matches!(bytes.get(pos), Some(b'e' | b'E')) {
            let rest = &text[pos + 1..];
            exponent = rest.parse().map_err(|_| NumberError::Invalid)?;
            if exponent.abs() > 10_000 {
                return Err(NumberError::Range);
            }
        } else if pos != bytes.len() {
            return Err(NumberError::Invalid);
        }
        if too_precise {
            return Err(NumberError::Precision);
        }
        if coefficient == 0 {
            return Ok(Self::ZERO);
        }
        let exp = i32::try_from(zeros - fraction + exponent).map_err(|_| NumberError::Range)?;
        Self::canonical(neg, coefficient, exp).ok_or(NumberError::Range)
    }
}

impl fmt::Display for Number {
    /// Plain positional notation; never an exponent.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.coefficient().to_string();
        let exp = i32::from(self.exp);
        let mut body = if exp >= 0 {
            digits + &"0".repeat(exp as usize)
        } else {
            let places = exp.unsigned_abs() as usize;
            if places < digits.len() {
                let split = digits.len() - places;
                format!("{}.{}", &digits[..split], &digits[split..])
            } else {
                format!("0.{}{digits}", "0".repeat(places - digits.len()))
            }
        };
        if self.neg {
            body.insert(0, '-');
        }
        f.pad(&body)
    }
}

impl fmt::Debug for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl serde::Serialize for Number {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Number {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = Number;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a decimal string")
            }
            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Number, E> {
                text.parse().map_err(E::custom)
            }
        }
        deserializer.deserialize_str(Visitor)
    }
}

impl Neg for Number {
    type Output = Self;
    fn neg(self) -> Self {
        self.negated()
    }
}

macro_rules! operator {
    ($trait:ident, $method:ident, $checked:ident) => {
        impl $trait for Number {
            type Output = Self;
            /// # Panics
            /// On overflow or a zero divisor; use the checked form for data.
            fn $method(self, other: Self) -> Self {
                self.$checked(other).expect("numeric overflow")
            }
        }
    };
}
operator!(Add, add, checked_add);
operator!(Sub, sub, checked_sub);
operator!(Mul, mul, checked_mul);
operator!(Div, div, checked_div);
operator!(Rem, rem, checked_rem);

impl MulAssign for Number {
    fn mul_assign(&mut self, other: Self) {
        *self = *self * other;
    }
}

/// Just enough unsigned 256-bit arithmetic for exact intermediates.
/// Limbs are little-endian.
#[derive(Clone, Copy, PartialEq, Eq)]
struct U256([u64; 4]);

impl U256 {
    fn from_u128(value: u128) -> Self {
        Self([value as u64, (value >> 64) as u64, 0, 0])
    }

    fn low_u128(&self) -> u128 {
        (u128::from(self.0[1]) << 64) | u128::from(self.0[0])
    }

    fn product(a: u128, b: u128) -> Self {
        let a = [a as u64, (a >> 64) as u64];
        let b = [b as u64, (b >> 64) as u64];
        let mut out = [0u64; 4];
        for (i, &x) in a.iter().enumerate() {
            let mut carry = 0u128;
            for (j, &y) in b.iter().enumerate() {
                let current = u128::from(x) * u128::from(y) + u128::from(out[i + j]) + carry;
                out[i + j] = current as u64;
                carry = current >> 64;
            }
            out[i + 2] = carry as u64;
        }
        Self(out)
    }

    fn mul_pow10(&mut self, mut exp: u32) {
        while exp > 0 {
            let step = exp.min(19);
            let factor = u128::from(10u64.pow(step));
            let mut carry = 0u128;
            for limb in &mut self.0 {
                let current = u128::from(*limb) * factor + carry;
                *limb = current as u64;
                carry = current >> 64;
            }
            debug_assert_eq!(carry, 0, "intermediate exceeds 256 bits");
            exp -= step;
        }
    }

    fn add(&mut self, other: &Self) {
        let mut carry = false;
        for (limb, &rhs) in self.0.iter_mut().zip(&other.0) {
            let (sum, first) = limb.overflowing_add(rhs);
            let (sum, second) = sum.overflowing_add(u64::from(carry));
            *limb = sum;
            carry = first || second;
        }
    }

    /// Requires `self >= other`.
    fn sub(&mut self, other: &Self) {
        let mut borrow = false;
        for (limb, &rhs) in self.0.iter_mut().zip(&other.0) {
            let (difference, first) = limb.overflowing_sub(rhs);
            let (difference, second) = difference.overflowing_sub(u64::from(borrow));
            *limb = difference;
            borrow = first || second;
        }
    }

    fn div_rem_small(&mut self, divisor: u64) -> u64 {
        let mut remainder = 0u128;
        for limb in self.0.iter_mut().rev() {
            let current = (remainder << 64) | u128::from(*limb);
            *limb = (current / u128::from(divisor)) as u64;
            remainder = current % u128::from(divisor);
        }
        remainder as u64
    }

    /// Divide in place by a divisor below `2^127`; returns the remainder.
    fn div_rem(&mut self, divisor: u128) -> u128 {
        debug_assert!(divisor != 0 && divisor < (1 << 127));
        if let Ok(small) = u64::try_from(divisor) {
            return u128::from(self.div_rem_small(small));
        }
        let mut remainder = 0u128;
        let mut quotient = [0u64; 4];
        for bit in (0..256).rev() {
            remainder = (remainder << 1) | u128::from((self.0[bit / 64] >> (bit % 64)) & 1);
            if remainder >= divisor {
                remainder -= divisor;
                quotient[bit / 64] |= 1 << (bit % 64);
            }
        }
        self.0 = quotient;
        remainder
    }
}

impl Ord for U256 {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.iter().rev().cmp(other.0.iter().rev())
    }
}

impl PartialOrd for U256 {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(text: &str) -> Number {
        text.parse().unwrap()
    }

    const NINES: &str = "99999999999999999999999999999999999999"; // 38 digits

    #[test]
    fn parses_and_renders_canonically() {
        for (input, output) in [
            ("0", "0"),
            ("-0.000", "0"),
            ("1.50", "1.5"),
            ("+0012", "12"),
            ("-.5", "-0.5"),
            ("5.", "5"),
            ("1e3", "1000"),
            ("12.34E-4", "0.001234"),
            (NINES, NINES),
            (
                "1.2345678901234567890123456789012345678",
                "1.2345678901234567890123456789012345678",
            ),
        ] {
            assert_eq!(n(input).to_string(), output, "{input}");
        }
        assert_eq!(n("1E-130").to_string().len(), 132);
        assert_eq!(n("1E125").to_string().len(), 126);
    }

    #[test]
    fn parsing_never_rounds() {
        let thirty_nine = "1.23456789012345678901234567890123456789";
        assert_eq!(thirty_nine.parse::<Number>(), Err(NumberError::Precision));
        assert_eq!("1E126".parse::<Number>(), Err(NumberError::Range));
        for bad in ["", "-", ".", "1.2.3", "1e", "abc", " 1", "1 ", "NaN"] {
            assert_eq!(bad.parse::<Number>(), Err(NumberError::Invalid), "{bad:?}");
        }
        // Trailing zeros are not significant digits.
        let padded = format!("1{}", "0".repeat(100));
        assert_eq!(n(&padded).to_string(), padded);
    }

    #[test]
    fn range_boundaries() {
        assert_eq!(n("1E-131"), Number::ZERO);
        assert!(n("9E125").checked_mul(n("10")).is_none());
        assert_eq!(n("1E-130").checked_div(n("10")), Some(Number::ZERO));
    }

    #[test]
    fn arithmetic_is_exact_within_38_digits() {
        assert_eq!(n(NINES) + Number::ONE, n("1E38"));
        assert_eq!(n(NINES) - n(NINES), Number::ZERO);
        assert_eq!(
            n("12345678901234567890.123456789012345678") + n("0.000000000000000001"),
            n("12345678901234567890.123456789012345679")
        );
        assert_eq!(n("0.1") + n("0.2"), n("0.3"));
        assert_eq!(
            n("1E37") - n("0.5"),
            n("9999999999999999999999999999999999999.5")
        );
        assert_eq!(
            n("9999999999999999999") * n("9999999999999999999"),
            n("99999999999999999980000000000000000001")
        );
        assert_eq!(n("1E40") + n("1"), n("1E40"));
        assert_eq!(n("-5") + n("3.25"), n("-1.75"));
    }

    #[test]
    fn rounding_beyond_38_digits_is_half_away_from_zero() {
        // 39-digit intermediates.
        assert_eq!(n(NINES) + n("0.5"), n("1E38"));
        assert_eq!(n(NINES) + n("0.4"), n(NINES));
        assert_eq!(-n(NINES) - n("0.5"), n("-1E38"));
        assert_eq!(
            n("1") / n("3"),
            n("0.33333333333333333333333333333333333333")
        );
        assert_eq!(
            n("2") / n("3"),
            n("0.66666666666666666666666666666666666667")
        );
        assert_eq!(n("1") / n("8"), n("0.125"));
        assert_eq!(
            n(NINES) / n("99999999999999999999999999999999999998"),
            n("1.0000000000000000000000000000000000000")
        );
    }

    #[test]
    fn remainder_follows_the_dividend_sign() {
        assert_eq!(n("7") % n("3"), n("1"));
        assert_eq!(n("-7") % n("3"), n("-1"));
        assert_eq!(n("7.5") % n("2"), n("1.5"));
        assert_eq!(n("7") % n("0.3"), n("0.1"));
        assert_eq!(n("1E100") % n("7"), n("4"));
        assert_eq!(n("5") % n("1E60"), n("5"));
        assert!(n("1").checked_rem(Number::ZERO).is_none());
    }

    #[test]
    fn rounding_positions_and_strategies() {
        let value = n("-1234.5675");
        use RoundingStrategy::{MidpointAwayFromZero, ToZero};
        assert_eq!(
            value.round_dp_with_strategy(3, MidpointAwayFromZero),
            n("-1234.568")
        );
        assert_eq!(value.round_dp_with_strategy(3, ToZero), n("-1234.567"));
        assert_eq!(
            value.round_to_scale(-2, MidpointAwayFromZero),
            Some(n("-1200"))
        );
        assert_eq!(
            value.round_to_scale(-4, MidpointAwayFromZero),
            Some(Number::ZERO)
        );
        assert_eq!(
            n("5000").round_to_scale(-4, MidpointAwayFromZero),
            Some(n("10000"))
        );
        assert_eq!(n("-1.5").floor(), n("-2"));
        assert_eq!(n("-1.5").ceil(), n("-1"));
        assert_eq!(n("1E-100").ceil(), Number::ONE);
        assert_eq!(n("-1.25").fract(), n("-0.25"));
    }

    #[test]
    fn ordering_and_conversions() {
        let sorted = [
            "-1E125",
            "-10",
            "-9.5",
            "-1E-130",
            "0",
            "1E-130",
            "0.5",
            "5",
            "50",
            "51",
            "18446744073709551615",
            NINES,
            "1E125",
        ];
        for pair in sorted.windows(2) {
            assert!(n(pair[0]) < n(pair[1]), "{pair:?}");
        }
        assert_eq!(Number::from(u64::MAX).to_string(), "18446744073709551615");
        assert_eq!(Number::from(i64::MIN).to_i64(), Some(i64::MIN));
        assert_eq!(n("1.5").to_i64(), None);
        assert_eq!(Number::try_from(0.1), Ok(n("0.1")));
        assert!(Number::try_from(1e300).is_err());
        assert_eq!(
            Number::try_from(1152921504606846976.0),
            Ok(n("1152921504606846976"))
        );
        assert_eq!(n("2.5").to_f64(), 2.5);
        assert_eq!(n("1E100").to_f64(), 1e100);
    }

    #[test]
    fn differential_against_i128_integers() {
        // Deterministic LCG; operands small enough that i128 is an oracle.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 8) as i64 % 1_000_000_000_000_000_000
        };
        for _ in 0..20_000 {
            let (a, b) = (next(), next());
            let (x, y) = (Number::from(a), Number::from(b));
            let (a, b) = (i128::from(a), i128::from(b));
            assert_eq!((x + y).to_i128(), Some(a + b));
            assert_eq!((x - y).to_i128(), Some(a - b));
            assert_eq!((x * y).to_i128(), Some(a * b));
            if b != 0 {
                assert_eq!((x % y).to_i128(), Some(a % b));
            }
            assert_eq!(x.cmp(&y), a.cmp(&b));
            // Multi-limb division: (a*b)/b is exact.
            if b != 0 {
                assert_eq!(((x * y) / y).to_i128(), Some(a));
            }
        }
    }
}

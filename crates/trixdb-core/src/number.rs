//! Exact decimal numbers with Oracle `NUMBER` semantics.
//!
//! A [`Number`] is `coefficient * 10^exponent` with at most [`MAX_DIGITS`]
//! (40) significant digits and a magnitude in `1E-130 <= |x| < 1E126`, Oracle's
//! `NUMBER` domain. The value is always canonical (no trailing zeros in the
//! coefficient; zero has exponent zero), so equality and hashing are
//! representation equality. Like Oracle, the value carries no scale: `1.50` and
//! `1.5` are the same number, and fixed-scale rendering is a property of the
//! column, not of the value.
//!
//! Oracle holds twenty base-100 digits aligned to the decimal point, so a value
//! whose integer part has an odd number of digits keeps 39 significant digits
//! and any other keeps 40. Arithmetic is exact up to that and rounds half away
//! from zero beyond it. [`FromStr`] never rounds: input carrying more digits is
//! rejected. [`Number::parse_rounding`] rounds as an Oracle literal does.
//!
//! The method names follow `rust_decimal::Decimal`, which this type replaced.

use std::cmp::Ordering;
use std::fmt;
use std::ops::{Add, Div, Mul, MulAssign, Neg, Rem, Sub};
use std::str::FromStr;

/// Significant decimal digits a [`Number`] holds.
pub const MAX_DIGITS: u32 = 40;
/// The widest precision a decimal column may declare.
pub const MAX_PRECISION: u32 = 38;
/// Digits a `u128` coefficient holds without a further check.
const NATIVE_DIGITS: u32 = 38;
/// `|x| < 10^MAX_ADJUSTED`.
const MAX_ADJUSTED: i32 = 126;
/// `|x| >= 10^(MIN_ADJUSTED - 1)`, i.e. `1E-130`.
const MIN_ADJUSTED: i32 = -129;

/// Exponents at which any 64-bit coefficient is inside the domain.
const SMALL_EXPONENTS: std::ops::RangeInclusive<i32> = -128..=100;
/// Powers of ten whose product with a 64-bit coefficient fits an `i128`.
const POWERS: [u64; 19] = {
    let mut powers = [1; 19];
    let mut at = 1;
    while at < powers.len() {
        powers[at] = powers[at - 1] * 10;
        at += 1;
    }
    powers
};

/// Exact Oracle `NUMBER` value.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Number {
    lo: u64,
    hi: u64,
    exp: i16,
    /// The bits of the coefficient above `hi`.
    top: u8,
    neg: bool,
}

/// A running sum of numbers, exact and in machine integers for as long as it
/// has no more digits than every [`Number`] can hold.
#[derive(Debug, Clone, Copy)]
pub struct ExactSum {
    total: i128,
    exp: i32,
}

impl ExactSum {
    const LIMIT: u128 = 10u128.pow(NATIVE_DIGITS);

    /// A sum of `first` alone, unless its coefficient is too wide.
    #[must_use]
    pub fn new(first: Number) -> Option<Self> {
        let exp = i32::from(first.exp);
        let total = first.small()?;
        (-64..=62).contains(&exp).then_some(Self { total, exp })
    }

    /// Add `value`; `false`, leaving the sum as it was, if that needs a
    /// [`Number`] of its own.
    #[inline]
    #[must_use]
    pub fn add(&mut self, value: Number) -> bool {
        let Some(added) = value.small() else {
            return false;
        };
        let shift = i32::from(value.exp) - self.exp;
        let Some(factor) = POWERS.get(shift.unsigned_abs() as usize) else {
            return added == 0;
        };
        let factor = i128::from(*factor);
        let (sum, exp) = if shift >= 0 {
            (self.total.checked_add(added * factor), self.exp)
        } else {
            let scaled = self.total.checked_mul(factor);
            (
                scaled.and_then(|total| total.checked_add(added)),
                i32::from(value.exp),
            )
        };
        match sum {
            Some(total) if total.unsigned_abs() < Self::LIMIT && exp >= -64 => {
                *self = Self { total, exp };
                true
            }
            _ => false,
        }
    }

    #[must_use]
    pub fn value(&self) -> Number {
        Number::canonical(self.total < 0, self.total.unsigned_abs(), self.exp)
            .expect("38 digits at a small exponent are inside the domain")
    }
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
            Self::Precision => "number has more significant digits than NUMBER holds",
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
            top: 0,
            neg,
        }
    }

    /// The coefficient when it fits the native width.
    fn native(&self) -> Option<u128> {
        (self.top == 0).then_some((u128::from(self.hi) << 64) | u128::from(self.lo))
    }

    /// The coefficient as a signed integer when a machine word holds it, as
    /// it does for nearly every number stored. What follows from these takes
    /// one or two machine operations.
    #[inline]
    fn small(&self) -> Option<i128> {
        (self.hi == 0 && self.top == 0).then(|| {
            let magnitude = i128::from(self.lo);
            if self.neg { -magnitude } else { magnitude }
        })
    }

    /// `±coefficient * 10^exp` for a coefficient of one machine word and an
    /// exponent that keeps the value inside the domain.
    #[inline]
    fn from_small(neg: bool, mut coefficient: u64, mut exp: i32) -> Self {
        debug_assert!((SMALL_EXPONENTS).contains(&exp));
        if coefficient == 0 {
            return Self::ZERO;
        }
        while coefficient.is_multiple_of(10) {
            coefficient /= 10;
            exp += 1;
        }
        Self::raw(neg, u128::from(coefficient), exp as i16)
    }

    /// Two small coefficients at the smaller of the exponents, when aligning
    /// them stays within 128 bits.
    #[inline]
    fn aligned_small(&self, other: &Self) -> Option<(i128, i128, i32)> {
        let (a, b) = (self.small()?, other.small()?);
        let shift = i32::from(self.exp) - i32::from(other.exp);
        let factor = |shift: i32| {
            POWERS
                .get(shift.unsigned_abs() as usize)
                .copied()
                .map(i128::from)
        };
        Some(if shift >= 0 {
            (a * factor(shift)?, b, i32::from(other.exp))
        } else {
            (a, b * factor(shift)?, i32::from(self.exp))
        })
    }

    fn coefficient(&self) -> Wide {
        Wide([self.lo, self.hi, u64::from(self.top), 0, 0])
    }

    /// Significant digits of the coefficient.
    fn digits(&self) -> u32 {
        match self.native() {
            Some(value) => digit_count(value),
            None => self.coefficient().digit_count(),
        }
    }

    /// Significant digits kept for a value below `10^adjusted`.
    const fn kept_digits(adjusted: i32) -> u32 {
        MAX_DIGITS - (adjusted.rem_euclid(2)) as u32
    }

    /// Power-of-ten position just above a nonzero value:
    /// `10^(adjusted-1) <= |x| < 10^adjusted`.
    #[must_use]
    pub fn adjusted(&self) -> i32 {
        self.digits() as i32 + i32::from(self.exp)
    }

    /// Canonicalize a coefficient that already fits `MAX_DIGITS`.
    fn canonical(neg: bool, mut coefficient: u128, mut exp: i32) -> Option<Self> {
        if SMALL_EXPONENTS.contains(&exp)
            && let Ok(small) = u64::try_from(coefficient)
        {
            return Some(Self::from_small(neg, small, exp));
        }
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

    /// Canonicalize a wide intermediate, rounding half away from zero to the
    /// digits `NUMBER` keeps.
    #[inline]
    fn from_native(neg: bool, coefficient: u128, exp: i32) -> Option<Self> {
        match u64::try_from(coefficient) {
            Ok(small) if SMALL_EXPONENTS.contains(&exp) => Some(Self::from_small(neg, small, exp)),
            _ => Self::from_wide(neg, Wide::from_u128(coefficient), exp),
        }
    }

    /// As [`Self::from_native`], of any width.
    fn from_wide(neg: bool, mut wide: Wide, mut exp: i32) -> Option<Self> {
        if let Some(native) = wide.native()
            && native < pow10(NATIVE_DIGITS)
        {
            return Self::canonical(neg, native, exp);
        }
        let digits = wide.digit_count();
        let kept = Self::kept_digits(digits as i32 + exp);
        if digits > kept {
            let mut last_dropped = 0;
            for _ in kept..digits {
                last_dropped = wide.div_rem_small(10);
            }
            exp = exp.checked_add((digits - kept) as i32)?;
            if last_dropped >= 5 {
                wide.add(&Wide::from_u128(1));
            }
        }
        while !wide.is_zero() {
            let mut next = wide;
            if next.div_rem_small(10) != 0 {
                break;
            }
            wide = next;
            exp = exp.checked_add(1)?;
        }
        if let Some(native) = wide.native() {
            return Self::canonical(neg, native, exp);
        }
        let adjusted = i32::try_from(wide.digit_count()).ok()?.checked_add(exp)?;
        if adjusted > MAX_ADJUSTED {
            return None;
        }
        if adjusted < MIN_ADJUSTED {
            return Some(Self::ZERO);
        }
        Some(Self {
            lo: wide.0[0],
            hi: wide.0[1],
            exp: exp as i16,
            top: wide.0[2] as u8,
            neg,
        })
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

    /// `±coefficient * 10^exp`, rejecting what `NUMBER` cannot hold exactly.
    pub fn try_from_parts(
        neg: bool,
        coefficient: impl Into<Wide>,
        mut exp: i32,
    ) -> Result<Self, NumberError> {
        let mut coefficient = coefficient.into();
        if let Some(native) = coefficient.native()
            && native <= u128::from(u64::MAX)
        {
            return Self::canonical(neg, native, exp).ok_or(NumberError::Range);
        }
        while !coefficient.is_zero() {
            let mut next = coefficient;
            if next.div_rem_small(10) != 0 {
                break;
            }
            coefficient = next;
            exp += 1;
        }
        let digits = coefficient.digit_count();
        if digits > MAX_PRECISION && digits > Self::kept_digits(digits as i32 + exp) {
            return Err(NumberError::Precision);
        }
        Self::from_wide(neg, coefficient, exp).ok_or(NumberError::Range)
    }

    /// Append the stored form: nothing for zero, else a byte of the sign and
    /// the exponent (biased by 64, or 127 and two more bytes) and the
    /// coefficient in as few little-endian bytes as hold it.
    pub fn write_compact(&self, out: &mut Vec<u8>) {
        if self.is_zero() {
            return;
        }
        let sign = u8::from(self.neg) << 7;
        match self.exp {
            exp @ -64..=62 => out.push(sign | (exp + 64) as u8),
            exp => {
                out.push(sign | 0x7f);
                out.extend_from_slice(&exp.to_le_bytes());
            }
        }
        let mut digits = [0; 17];
        digits[..8].copy_from_slice(&self.lo.to_le_bytes());
        digits[8..16].copy_from_slice(&self.hi.to_le_bytes());
        digits[16] = self.top;
        let len = match (self.top, self.hi) {
            (0, 0) => 8 - self.lo.leading_zeros() as usize / 8,
            (0, hi) => 16 - hi.leading_zeros() as usize / 8,
            _ => 17,
        };
        out.extend_from_slice(&digits[..len]);
    }

    /// Read what [`Self::write_compact`] wrote. `None` for any other bytes:
    /// equality compares the parts, so only the canonical form may enter.
    #[must_use]
    pub fn read_compact(bytes: &[u8]) -> Option<Self> {
        let Some((&head, rest)) = bytes.split_first() else {
            return Some(Self::ZERO);
        };
        let neg = head & 0x80 != 0;
        let (exp, digits) = match head & 0x7f {
            0x7f => {
                let (exp, digits) = rest.split_first_chunk::<2>()?;
                (i16::from_le_bytes(*exp), digits)
            }
            biased => (i16::from(biased) - 64, rest),
        };
        if *digits.last()? == 0 {
            return None;
        }
        if digits.len() <= 8 {
            let lo = digits
                .iter()
                .rev()
                .fold(0, |value, byte| value << 8 | u64::from(*byte));
            // At most twenty digits, so an exponent this small is in range.
            if (-64..=62).contains(&exp) {
                return (lo % 10 != 0).then_some(Self::raw(neg, u128::from(lo), exp));
            }
        }
        if digits.len() > 17 {
            return None;
        }
        let mut wide = [0; 24];
        wide[..digits.len()].copy_from_slice(digits);
        let word = |at: usize| u64::from_le_bytes(wide[at..at + 8].try_into().expect("8 bytes"));
        let coefficient = Wide([word(0), word(8), word(16), 0, 0]);
        let value = Self::try_from_parts(neg, coefficient, i32::from(exp)).ok()?;
        (value.exp == exp && value.coefficient().0 == coefficient.0).then_some(value)
    }

    #[must_use]
    pub fn parts(&self) -> (bool, Wide, i32) {
        (self.neg, self.coefficient(), i32::from(self.exp))
    }

    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.lo == 0 && self.hi == 0 && self.top == 0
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
        if self.exp == 0 {
            return self.small().and_then(|v| i64::try_from(v).ok());
        }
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
        let magnitude = self.native()?.checked_mul(10u128.checked_pow(exp)?)?;
        let magnitude = i128::try_from(magnitude).ok()?;
        Some(if self.neg { -magnitude } else { magnitude })
    }

    /// Nearest `f64`.
    #[must_use]
    pub fn to_f64(&self) -> f64 {
        let coefficient = self.native().unwrap_or(u128::MAX);
        let magnitude = if coefficient < (1 << 53) && self.exp.unsigned_abs() <= 22 {
            // Both operands are exact, so one operation rounds correctly.
            let power = 10f64.powi(i32::from(self.exp.unsigned_abs()));
            if self.exp < 0 {
                coefficient as f64 / power
            } else {
                coefficient as f64 * power
            }
        } else {
            format!("{}e{}", self.coefficient(), self.exp)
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
        // Dropping more digits than there can be leaves a fraction below one
        // half.
        let mut kept = self.coefficient();
        let mut last_dropped = 0;
        if drop > MAX_DIGITS {
            kept = Wide::from_u128(0);
        } else {
            for _ in 0..drop {
                last_dropped = kept.div_rem_small(10);
            }
        }
        let up_half = last_dropped >= 5;
        // Canonical form: `exp < target` implies a nonzero discarded part.
        let away = match strategy {
            RoundingStrategy::MidpointAwayFromZero => up_half,
            RoundingStrategy::ToZero => false,
            RoundingStrategy::ToNegativeInfinity => self.neg,
            RoundingStrategy::ToPositiveInfinity => !self.neg,
        };
        if away {
            kept.add(&Wide::from_u128(1));
        }
        Self::from_wide(self.neg, kept, target)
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
    #[inline]
    pub fn checked_add(self, other: Self) -> Option<Self> {
        if other.is_zero() {
            return Some(self);
        }
        if self.is_zero() {
            return Some(other);
        }
        if let Some((a, b, exp)) = self.aligned_small(&other)
            && let Some(sum) = a.checked_add(b)
        {
            return Self::from_native(sum < 0, sum.unsigned_abs(), exp);
        }
        self.add_wide(other)
    }

    /// The sum of two nonzero numbers of any width.
    fn add_wide(self, other: Self) -> Option<Self> {
        // Equal exponents add as machine integers.
        if self.exp == other.exp
            && self.top == 0
            && other.top == 0
            && self.hi < (1 << 62)
            && other.hi < (1 << 62)
        {
            let signed = |n: &Self| {
                let magnitude = ((u128::from(n.hi) << 64) | u128::from(n.lo)) as i128;
                if n.neg { -magnitude } else { magnitude }
            };
            if let Some(sum) = signed(&self).checked_add(signed(&other)) {
                return Self::from_wide(
                    sum < 0,
                    Wide::from_u128(sum.unsigned_abs()),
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
        let mut a = big.coefficient();
        a.mul_pow10(u32::from((big.exp - exp).unsigned_abs()));
        let mut b = small.coefficient();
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
    #[inline]
    pub fn checked_mul(self, other: Self) -> Option<Self> {
        if let (Some(a), Some(b)) = (self.small(), other.small()) {
            let product = a.unsigned_abs() * b.unsigned_abs();
            return Self::from_native(
                self.neg != other.neg,
                product,
                i32::from(self.exp) + i32::from(other.exp),
            );
        }
        Self::from_wide(
            self.neg != other.neg,
            Wide::product(&self.coefficient(), &other.coefficient()),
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
        // At least one guard digit beyond the ones kept.
        let shift = MAX_DIGITS + 1 + other.digits() - self.digits();
        let mut wide = self.coefficient();
        wide.mul_pow10(shift);
        wide.div_rem(&other.coefficient());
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
        let (mut remainder, mut divisor) = (self.coefficient(), other.coefficient());
        let shift = i32::from(self.exp) - i32::from(other.exp);
        if shift >= 0 {
            remainder = remainder.div_rem(&divisor);
            for _ in 0..shift {
                remainder.mul_pow10(1);
                remainder = remainder.div_rem(&divisor);
            }
            return Self::from_wide(self.neg, remainder, i32::from(other.exp));
        }
        let shift = shift.unsigned_abs();
        if shift > MAX_DIGITS {
            // The divisor exceeds every dividend of `MAX_DIGITS` digits.
            return Some(self);
        }
        divisor.mul_pow10(shift);
        Self::from_wide(self.neg, remainder.div_rem(&divisor), i32::from(self.exp))
    }

    /// The value of `text` as an Oracle numeric literal: digits beyond the
    /// ones `NUMBER` holds are rounded off.
    pub fn parse_rounding(text: &str) -> Result<Self, NumberError> {
        match text.parse() {
            Err(NumberError::Precision) => {}
            other => return other,
        }
        let (mantissa, exponent) = match text.find(['e', 'E']) {
            Some(at) => (
                &text[..at],
                text[at + 1..]
                    .parse::<i32>()
                    .map_err(|_| NumberError::Invalid)?,
            ),
            None => (text, 0),
        };
        let neg = mantissa.starts_with('-');
        let point = mantissa.find('.');
        let digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).collect();
        let first = digits
            .iter()
            .position(|digit| *digit != b'0')
            .unwrap_or(digits.len());
        let integer = mantissa[..point.unwrap_or(mantissa.len())]
            .bytes()
            .filter(u8::is_ascii_digit)
            .count() as i32;
        // One digit beyond the kept ones decides the rounding.
        let used = &digits[first..digits.len().min(first + MAX_DIGITS as usize + 1)];
        let mut wide = Wide::from_u128(0);
        for digit in used {
            wide.mul_pow10(1);
            wide.add(&Wide::from_u128(u128::from(digit - b'0')));
        }
        let exp = integer - first as i32 - used.len() as i32;
        Self::from_wide(neg, wide, exp.saturating_add(exponent)).ok_or(NumberError::Range)
    }

    /// The value rounded to `bits` significant binary digits, as `FLOAT(bits)`
    /// stores it: to the decimal digits that many bits are worth.
    #[must_use]
    pub fn round_to_binary_precision(&self, bits: u8) -> Self {
        let digits = (f64::from(bits) * std::f64::consts::LOG10_2).ceil() as i32;
        self.round_to_scale(
            digits - self.adjusted(),
            RoundingStrategy::MidpointAwayFromZero,
        )
        .unwrap_or(*self)
    }
}

impl Default for Number {
    fn default() -> Self {
        Self::ZERO
    }
}

impl Ord for Number {
    fn cmp(&self, other: &Self) -> Ordering {
        if let Some((a, b, _)) = self.aligned_small(other) {
            return a.cmp(&b);
        }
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
            // Same leading position: align both coefficients.
            let align = |n: &Self| {
                let mut wide = n.coefficient();
                wide.mul_pow10(MAX_DIGITS - n.digits());
                wide
            };
            match (self.native(), other.native()) {
                (Some(x), Some(y)) if self.exp == other.exp => x.cmp(&y),
                _ => align(self).cmp(&align(other)),
            }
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
                let value = i128::from(value);
                Self::from_small(value < 0, value.unsigned_abs() as u64, 0)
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
        let mut coefficient = Wide::from_u128(0);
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
                    } else if digits == 0 {
                        coefficient = Wide::from_u128(u128::from(byte - b'0'));
                        digits = 1;
                        zeros = 0;
                    } else if i64::from(digits) + zeros + 1 > i64::from(MAX_DIGITS) {
                        too_precise = true;
                    } else {
                        let step = zeros as u32 + 1;
                        coefficient.mul_pow10(step);
                        coefficient.add(&Wide::from_u128(u128::from(byte - b'0')));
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
        if digits == 0 {
            return Ok(Self::ZERO);
        }
        let exp = i32::try_from(zeros - fraction + exponent).map_err(|_| NumberError::Range)?;
        if digits > MAX_PRECISION && digits > Self::kept_digits(digits as i32 + exp) {
            return Err(NumberError::Precision);
        }
        Self::from_wide(neg, coefficient, exp).ok_or(NumberError::Range)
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

/// An unsigned integer wide enough for the product of two coefficients, or a
/// coefficient aligned to another's exponent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wide([u64; 5]);

impl From<u128> for Wide {
    fn from(value: u128) -> Self {
        Self::from_u128(value)
    }
}

impl fmt::Display for Wide {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(native) = self.native() {
            return write!(f, "{native}");
        }
        let mut rest = *self;
        let low = rest.div_rem_small(10_000_000_000_000_000_000);
        write!(f, "{rest}{low:019}")
    }
}

impl Wide {
    const fn from_u128(value: u128) -> Self {
        Self([value as u64, (value >> 64) as u64, 0, 0, 0])
    }

    /// The value when a `u128` holds it.
    #[must_use]
    pub fn native(&self) -> Option<u128> {
        (self.0[2] == 0 && self.0[3] == 0 && self.0[4] == 0)
            .then(|| (u128::from(self.0[1]) << 64) | u128::from(self.0[0]))
    }

    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.0 == [0; 5]
    }

    fn digit_count(&self) -> u32 {
        let mut count = 0;
        let mut rest = *self;
        loop {
            if let Some(native) = rest.native() {
                return count + digit_count(native);
            }
            rest.div_rem_small(10_000_000_000_000_000_000);
            count += 19;
        }
    }

    fn product(a: &Self, b: &Self) -> Self {
        let mut out = [0u64; 5];
        for (i, &x) in a.0.iter().enumerate().filter(|(_, x)| **x != 0) {
            let mut carry = 0u128;
            for (j, &y) in b.0.iter().enumerate().take(5 - i) {
                let current = u128::from(x) * u128::from(y) + u128::from(out[i + j]) + carry;
                out[i + j] = current as u64;
                carry = current >> 64;
            }
            debug_assert_eq!(carry, 0, "product exceeds the wide form");
        }
        Self(out)
    }

    /// Multiply by `10^exp`.
    pub fn mul_pow10(&mut self, mut exp: u32) {
        while exp > 0 {
            let step = exp.min(19);
            let factor = u128::from(10u64.pow(step));
            let mut carry = 0u128;
            for limb in &mut self.0 {
                let current = u128::from(*limb) * factor + carry;
                *limb = current as u64;
                carry = current >> 64;
            }
            debug_assert_eq!(carry, 0, "intermediate exceeds the wide form");
            exp -= step;
        }
    }

    pub fn add(&mut self, other: &Self) {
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

    /// Divide in place; returns the remainder.
    pub fn div_rem_small(&mut self, divisor: u64) -> u64 {
        let mut remainder = 0u128;
        for limb in self.0.iter_mut().rev() {
            let current = (remainder << 64) | u128::from(*limb);
            *limb = (current / u128::from(divisor)) as u64;
            remainder = current % u128::from(divisor);
        }
        remainder as u64
    }

    /// Divide in place by a nonzero divisor; returns the remainder.
    fn div_rem(&mut self, divisor: &Self) -> Self {
        if let Some(divisor) = divisor.native()
            && let Ok(small) = u64::try_from(divisor)
        {
            return Self::from_u128(u128::from(self.div_rem_small(small)));
        }
        let mut remainder = Self::from_u128(0);
        let mut quotient = [0u64; 5];
        for bit in (0..320).rev() {
            let mut carry = (self.0[bit / 64] >> (bit % 64)) & 1;
            for limb in &mut remainder.0 {
                let next = *limb >> 63;
                *limb = (*limb << 1) | carry;
                carry = next;
            }
            if remainder >= *divisor {
                remainder.sub(divisor);
                quotient[bit / 64] |= 1 << (bit % 64);
            }
        }
        self.0 = quotient;
        remainder
    }
}

impl Ord for Wide {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.iter().rev().cmp(other.0.iter().rev())
    }
}

impl PartialOrd for Wide {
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
    fn compact_form_round_trips_and_rejects_other_bytes() {
        let edges = [
            "0",
            "1",
            "-1",
            "255",
            "256",
            "0.01",
            "-12345678.91",
            "18446744073709551615",
            "18446744073709551616",
            "340282366920938463463374607431768211455",
            "9999999999999999999999999999999999999999",
            "-12.34567890123456789012345678901234567891",
            "1e62",
            "1e63",
            "1e125",
            "-1e-130",
            "1e-64",
            "1e-65",
        ];
        for text in edges {
            let value = n(text);
            let mut bytes = Vec::new();
            value.write_compact(&mut bytes);
            assert_eq!(Number::read_compact(&bytes), Some(value), "{text}");
            bytes.push(0);
            assert_eq!(Number::read_compact(&bytes), None, "{text} padded");
        }
        // No digits, a trailing decimal zero, out of range, too many digits.
        for bytes in [
            &[64][..],
            &[64, 10],
            &[0x7f, 126, 0, 1],
            &[0x7f, 64, 0, 1, 0],
            &[64; 19],
        ] {
            assert_eq!(Number::read_compact(bytes), None, "{bytes:?}");
        }
    }

    #[test]
    fn parsing_never_rounds() {
        // One digit before the point leaves 39 significant digits, two leave 40.
        let thirty_nine = "1.23456789012345678901234567890123456789";
        assert_eq!(n(thirty_nine).to_string(), thirty_nine);
        assert_eq!(
            format!("{thirty_nine}1").parse::<Number>(),
            Err(NumberError::Precision)
        );
        assert_eq!(
            Number::parse_rounding(&format!("{thirty_nine}6")),
            Ok(n("1.2345678901234567890123456789012345679"))
        );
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
    fn arithmetic_is_exact_within_the_kept_digits() {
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

    // Digits from `DUMP` on Oracle 23 Free: twenty base-100 digits aligned to
    // the decimal point.
    #[test]
    fn rounding_beyond_the_kept_digits_is_half_away_from_zero() {
        assert_eq!(n(NINES) + n("0.99"), n(&format!("{NINES}.99")));
        assert_eq!(n(NINES) + n("0.995"), n("1E38"));
        assert_eq!(n(NINES) + n("0.994"), n(&format!("{NINES}.99")));
        assert_eq!(-n(NINES) - n("0.995"), n("-1E38"));
        let repeated = |digit: &str, count| digit.repeat(count);
        assert_eq!(n("1") / n("3"), n(&format!("0.{}", repeated("3", 40))));
        assert_eq!(n("2") / n("3"), n(&format!("0.{}7", repeated("6", 39))));
        // One digit in the leading pair leaves 39.
        assert_eq!(n("20") / n("3"), n(&format!("6.{}7", repeated("6", 37))));
        assert_eq!(n("1") / n("8"), n("0.125"));
        assert_eq!(
            n("12345678901234567890") * n("12345678901234567891"),
            n("152415787532388367514250878776253619990")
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

    /// One operand or both past a machine word, or far apart: every path
    /// gives what aligning the wide coefficients gives.
    #[test]
    fn small_and_wide_paths_agree() {
        let coefficients = [
            "1",
            "7",
            "99",
            "9223372036854775807",
            "18446744073709551615",
            "18446744073709551617",
            "99999999999999999999999999999999999999",
        ];
        let mut numbers = vec![Number::ZERO];
        for coefficient in coefficients {
            for exp in [
                -130, -128, -40, -19, -18, -2, 0, 1, 18, 19, 60, 87, 100, 106,
            ] {
                for sign in ["", "-"] {
                    if let Ok(number) = format!("{sign}{coefficient}E{exp}").parse() {
                        numbers.push(number);
                    }
                }
            }
        }
        let align = |n: &Number, exp: i32| {
            let mut wide = n.coefficient();
            wide.mul_pow10((i32::from(n.exp) - exp) as u32);
            wide
        };
        for a in &numbers {
            for b in &numbers {
                let exp = i32::from(a.exp.min(b.exp));
                // Where the wide form holds both, it decides.
                if a.adjusted().max(b.adjusted()) - exp > 90 {
                    continue;
                }
                let (x, y) = (align(a, exp), align(b, exp));
                let signed = |n: &Number| !n.is_zero() && n.neg;
                let expected = match (signed(a), signed(b)) {
                    (false, false) => x.cmp(&y),
                    (true, true) => y.cmp(&x),
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                };
                assert_eq!(a.cmp(b), expected, "{a} {b}");
                let mut sum = x;
                let neg = if signed(a) == signed(b) {
                    sum.add(&y);
                    signed(a)
                } else if x >= y {
                    sum.sub(&y);
                    signed(a)
                } else {
                    sum = y;
                    sum.sub(&x);
                    signed(b)
                };
                let expected = Number::from_wide(neg, sum, exp);
                // Past the kept digits the small operand is dropped whole.
                if a.adjusted().abs_diff(b.adjusted()) <= MAX_DIGITS {
                    assert_eq!(a.checked_add(*b), expected, "{a} + {b}");
                }
                assert_eq!(
                    a.checked_mul(*b),
                    Number::from_wide(
                        signed(a) != signed(b),
                        Wide::product(&a.coefficient(), &b.coefficient()),
                        i32::from(a.exp) + i32::from(b.exp),
                    ),
                    "{a} * {b}"
                );
            }
        }
    }

    /// Sums of numbers of many sizes, against adding them one by one.
    #[test]
    fn an_exact_sum_is_the_sum_of_its_numbers() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let mut declined = 0;
        for round in 0..400 {
            let digits = [3, 9, 19][round % 3];
            let spread = [1, 6, 30][round / 3 % 3];
            let mut value = || {
                let magnitude = next(10u64.checked_pow(digits).unwrap_or(u64::MAX)) as i128;
                let mantissa = if next(2) == 0 { magnitude } else { -magnitude };
                Number::from_i128_with_scale(mantissa, next(spread) as u32)
            };
            let first = value();
            let mut plain = first;
            let Some(mut exact) = ExactSum::new(first) else {
                panic!("{first} is small");
            };
            for _ in 0..200 {
                let value = value();
                let before = exact.value();
                if !exact.add(value) {
                    assert_eq!(exact.value(), before);
                    declined += 1;
                    break;
                }
                plain = plain.checked_add(value).unwrap();
                assert_eq!(exact.value(), plain);
            }
        }
        assert!(declined > 0);
    }
}

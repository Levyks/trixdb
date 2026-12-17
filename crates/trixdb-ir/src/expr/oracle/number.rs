//! Number format models, their inverse, and the default texts of numbers.

use trixdb_core::{DbError, Decimal, FunctionFault, RoundingStrategy, Value};

use super::nls::Nls;
use crate::value::number_value;

fn invalid_model() -> DbError {
    DbError::Function(FunctionFault::NumberFormat)
}

pub(super) fn invalid_number(text: &str) -> DbError {
    DbError::InvalidNumber {
        text: text.to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sign {
    /// A minus before a negative value, a blank before any other.
    Default,
    Leading,
    Trailing,
    /// `MI`: a minus after a negative value.
    Minus,
    /// `PR`: angle brackets around a negative value.
    Brackets,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Currency {
    None,
    Dollar,
    Local,
    Iso,
    Dual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Nine,
    Zero,
    Group,
    Comma,
}

/// A parsed model of digits. The other models have forms of their own.
#[derive(Debug)]
struct Digits {
    fill: bool,
    blank_zero: bool,
    sign: Sign,
    currency: Currency,
    integer: Vec<Slot>,
    /// `None` without a decimal point; the flag says `D` rather than `.`.
    point: Option<bool>,
    fraction: Vec<Slot>,
    /// `V`: digits the value is scaled by.
    scale: Option<u32>,
    exponent: bool,
}

#[derive(Debug)]
enum Model {
    Digits(Digits),
    Roman {
        fill: bool,
        upper: bool,
    },
    Hex {
        fill: bool,
        width: usize,
        zeros: usize,
        upper: bool,
    },
    Text {
        exponent: bool,
    },
}

fn parse_model(written: &str) -> Result<Model, DbError> {
    let upper = written.to_ascii_uppercase();
    let fill = upper.starts_with("FM");
    let body = if fill { &upper[2..] } else { &upper[..] };
    let as_written = &written[written.len() - body.len()..];
    match body {
        "RN" => {
            return Ok(Model::Roman {
                fill,
                upper: as_written.starts_with('R'),
            });
        }
        "TM" | "TM9" => return Ok(Model::Text { exponent: false }),
        "TME" => return Ok(Model::Text { exponent: true }),
        _ => {}
    }
    if body.contains('X') {
        let zeros = body.bytes().take_while(|b| *b == b'0').count();
        if body[zeros..].bytes().any(|b| b != b'X') {
            return Err(invalid_model());
        }
        return Ok(Model::Hex {
            fill,
            width: body.len(),
            zeros,
            upper: as_written.contains('X'),
        });
    }
    let mut model = Digits {
        fill,
        blank_zero: false,
        sign: Sign::Default,
        currency: Currency::None,
        integer: Vec::new(),
        point: None,
        fraction: Vec::new(),
        scale: None,
        exponent: false,
    };
    let mut rest = body;
    let mut first = true;
    while let Some(c) = rest.chars().next() {
        let mut length = 1;
        let set_currency = |model: &mut Digits, currency| {
            if model.currency == Currency::None {
                model.currency = currency;
                Ok(())
            } else {
                Err(invalid_model())
            }
        };
        let set_sign = |model: &mut Digits, sign| {
            if model.sign == Sign::Default {
                model.sign = sign;
                Ok(())
            } else {
                Err(invalid_model())
            }
        };
        match c {
            '9' | '0' => {
                let slot = if c == '9' { Slot::Nine } else { Slot::Zero };
                if let Some(scale) = &mut model.scale {
                    *scale += 1;
                } else if model.point.is_some() {
                    model.fraction.push(slot);
                } else {
                    model.integer.push(slot);
                }
            }
            ',' | 'G' => {
                if first || model.point.is_some() || model.scale.is_some() {
                    return Err(invalid_model());
                }
                model
                    .integer
                    .push(if c == 'G' { Slot::Group } else { Slot::Comma });
            }
            '.' | 'D' => {
                if model.point.is_some() || model.scale.is_some() {
                    return Err(invalid_model());
                }
                model.point = Some(c == 'D');
            }
            '$' => set_currency(&mut model, Currency::Dollar)?,
            'L' => set_currency(&mut model, Currency::Local)?,
            'C' => set_currency(&mut model, Currency::Iso)?,
            'U' => set_currency(&mut model, Currency::Dual)?,
            'B' => model.blank_zero = true,
            'V' if model.point.is_none() && model.scale.is_none() => model.scale = Some(0),
            'S' if first => set_sign(&mut model, Sign::Leading)?,
            'S' if rest.len() == 1 => set_sign(&mut model, Sign::Trailing)?,
            'M' if rest == "MI" => {
                set_sign(&mut model, Sign::Minus)?;
                length = 2;
            }
            'P' if rest == "PR" => {
                set_sign(&mut model, Sign::Brackets)?;
                length = 2;
            }
            'E' if rest.starts_with("EEEE") && !model.exponent => {
                model.exponent = true;
                length = 4;
            }
            _ => return Err(invalid_model()),
        }
        first = false;
        rest = &rest[length..];
    }
    let digits = |slots: &[Slot]| slots.iter().any(|s| matches!(s, Slot::Nine | Slot::Zero));
    if !digits(&model.integer) && !digits(&model.fraction) && model.scale.is_none() {
        return Err(invalid_model());
    }
    Ok(Model::Digits(model))
}

/// Decimal digits of an integral value's magnitude; empty for zero.
fn integral_digits(value: Decimal) -> String {
    let text = value.trunc().abs().to_string();
    if text == "0" { String::new() } else { text }
}

/// The fraction digits of `value`, padded or cut to `places`.
fn fraction_digits(value: Decimal, places: usize) -> String {
    let text = value.to_string();
    let digits = text.split_once('.').map_or("", |(_, digits)| digits);
    let mut digits = digits.to_string();
    digits.truncate(places);
    while digits.len() < places {
        digits.push('0');
    }
    digits
}

const ROMAN: [(u32, &str); 13] = [
    (1000, "M"),
    (900, "CM"),
    (500, "D"),
    (400, "CD"),
    (100, "C"),
    (90, "XC"),
    (50, "L"),
    (40, "XL"),
    (10, "X"),
    (9, "IX"),
    (5, "V"),
    (4, "IV"),
    (1, "I"),
];

fn roman(value: Decimal, fill: bool, upper: bool) -> String {
    let rounded = value.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
    let Some(mut rest) = rounded
        .to_i64()
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| (1..=3999).contains(v))
    else {
        return "#".repeat(15);
    };
    let mut out = String::new();
    for (unit, letters) in ROMAN {
        while rest >= unit {
            out.push_str(letters);
            rest -= unit;
        }
    }
    if !upper {
        out = out.to_lowercase();
    }
    if fill { out } else { format!("{out:>15}") }
}

/// `TO_CHAR(number, model)`.
pub(super) fn format(value: Decimal, model: &str, nls: &Nls) -> Result<String, DbError> {
    match parse_model(model)? {
        Model::Roman { fill, upper } => Ok(roman(value, fill, upper)),
        Model::Hex {
            fill,
            width,
            zeros,
            upper,
        } => {
            let rounded = value.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
            let overflow = || "#".repeat(width + 1);
            let Some(integer) = rounded.to_i128().filter(|v| *v >= 0) else {
                return Ok(overflow());
            };
            let mut digits = format!("{integer:X}");
            if digits.len() > width {
                return Ok(overflow());
            }
            if zeros > 0 {
                digits = format!("{digits:0>width$}");
            }
            if !upper {
                digits = digits.to_lowercase();
            }
            Ok(if fill {
                digits
            } else {
                format!("{digits:>width$}", width = width + 1)
            })
        }
        Model::Text { exponent } => Ok(if exponent {
            scientific_text(value, nls)
        } else {
            let text = plain_text(value, nls);
            if text.len() > 64 {
                scientific_text(value, nls)
            } else {
                text
            }
        }),
        Model::Digits(model) => Ok(format_digits(value, &model, nls)),
    }
}

fn format_digits(value: Decimal, model: &Digits, nls: &Nls) -> String {
    let negative = value.is_sign_negative() && !value.is_zero();
    let mut magnitude = value.abs();
    if let Some(scale) = model.scale {
        let (_, coefficient, exp) = magnitude.parts();
        magnitude =
            Decimal::try_from_parts(false, coefficient, exp + scale as i32).unwrap_or(magnitude);
    }
    let mut exponent = 0;
    if model.exponent {
        exponent = if magnitude.is_zero() {
            0
        } else {
            magnitude.adjusted() - 1
        };
        let (_, coefficient, exp) = magnitude.parts();
        magnitude =
            Decimal::try_from_parts(false, coefficient, exp - exponent).unwrap_or(magnitude);
    }
    let places = model.fraction.len();
    let mut rounded =
        magnitude.round_dp_with_strategy(places as u32, RoundingStrategy::MidpointAwayFromZero);
    if model.exponent && rounded >= Decimal::TEN {
        rounded = Decimal::ONE;
        exponent += 1;
    }
    let mut digits: Vec<char> = integral_digits(rounded).chars().collect();
    let mut slots = model.integer.clone();
    if let Some(scale) = model.scale {
        slots.extend(std::iter::repeat_n(Slot::Nine, scale as usize));
    }
    let positions = slots
        .iter()
        .filter(|slot| matches!(slot, Slot::Nine | Slot::Zero))
        .count();
    let currency = match model.currency {
        Currency::None => "",
        Currency::Dollar => "$",
        Currency::Local => nls.currency.as_str(),
        Currency::Iso => nls.iso_currency.as_str(),
        Currency::Dual => nls.dual_currency.as_str(),
    };
    // A currency name may take more room than the one column of a `$`.
    let currency_width = match model.currency {
        Currency::None => 0,
        Currency::Dollar => 1,
        Currency::Iso => 7,
        Currency::Local | Currency::Dual => 10,
    };
    let width = slots.len()
        + usize::from(model.point.is_some())
        + places
        + currency_width
        + if model.exponent { 5 } else { 0 }
        + if model.sign == Sign::Brackets { 2 } else { 1 };
    if digits.len() > positions {
        return "#".repeat(width);
    }
    if model.blank_zero && rounded.trunc().is_zero() && rounded.is_zero() {
        return if model.fill {
            String::new()
        } else {
            " ".repeat(width)
        };
    }
    let forced_from = slots
        .iter()
        .filter(|slot| matches!(slot, Slot::Nine | Slot::Zero))
        .position(|slot| *slot == Slot::Zero);
    let mut body: Vec<char> = Vec::new();
    let mut slot_index = positions;
    for slot in slots.iter().rev() {
        match slot {
            Slot::Nine | Slot::Zero => {
                slot_index -= 1;
                if let Some(digit) = digits.pop() {
                    body.push(digit);
                } else if forced_from.is_some_and(|from| slot_index >= from) {
                    body.push('0');
                }
            }
            Slot::Group | Slot::Comma => {
                if !digits.is_empty() || forced_from.is_some_and(|from| slot_index > from) {
                    body.push(if *slot == Slot::Group { nls.group } else { ',' });
                }
            }
        }
    }
    body.reverse();
    let mut body: String = body.into_iter().collect();
    if let Some(localized) = model.point {
        body.push(if localized { nls.decimal } else { '.' });
        let mut decimals = fraction_digits(rounded, places);
        if model.fill && !model.exponent {
            let keep = model
                .fraction
                .iter()
                .rposition(|slot| *slot == Slot::Zero)
                .map_or(0, |at| at + 1);
            while decimals.len() > keep && decimals.ends_with('0') {
                decimals.pop();
            }
        }
        body.push_str(&decimals);
    } else if body.is_empty() {
        body.push('0');
    }
    if model.exponent {
        let sign = if exponent < 0 { '-' } else { '+' };
        body.push_str(&format!("E{sign}{:02}", exponent.unsigned_abs()));
    }
    let body = format!("{currency}{body}");
    let signed = match model.sign {
        Sign::Brackets if negative => format!("<{body}>"),
        Sign::Brackets if model.fill => body,
        Sign::Brackets => format!(" {body} "),
        Sign::Minus if negative => format!("{body}-"),
        Sign::Minus if model.fill => body,
        Sign::Minus => format!("{body} "),
        Sign::Trailing => format!("{body}{}", if negative { '-' } else { '+' }),
        Sign::Leading => format!("{}{body}", if negative { '-' } else { '+' }),
        Sign::Default if negative => format!("-{body}"),
        Sign::Default => body,
    };
    if model.fill {
        signed
    } else {
        format!("{signed:>width$}")
    }
}

/// Every digit of a number without an exponent; Oracle writes no zero before
/// the decimal character.
fn plain_text(value: Decimal, nls: &Nls) -> String {
    let text = value.to_string();
    let (sign, digits) = match text.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", text.as_str()),
    };
    let digits = if digits.len() > 1 && digits.starts_with("0.") {
        &digits[1..]
    } else {
        digits
    };
    format!("{sign}{digits}").replace('.', &nls.decimal.to_string())
}

/// `d.ddd E±nn` with exactly the digits the value has.
fn scientific_text(value: Decimal, nls: &Nls) -> String {
    let (negative, coefficient, exp) = value.parts();
    let digits = coefficient.to_string();
    let exponent = exp + digits.len() as i32 - 1;
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    out.push_str(&digits[..1]);
    if digits.len() > 1 {
        out.push(nls.decimal);
        out.push_str(&digits[1..]);
    }
    let sign = if exponent < 0 { '-' } else { '+' };
    out.push_str(&format!("E{sign}{:02}", exponent.unsigned_abs()));
    out
}

/// The text of a number converted without a model: at most forty characters,
/// in scientific notation where the plain digits would not fit.
pub(super) fn default_text(value: Decimal, nls: &Nls) -> String {
    const WIDTH: usize = 40;
    let plain = plain_text(value, nls);
    if plain.chars().count() <= WIDTH {
        return plain;
    }
    let negative = value.is_sign_negative();
    let (_, coefficient, exp) = value.parts();
    let exponent = exp + coefficient.to_string().len() as i32 - 1;
    // A value near one only loses its last digits.
    if (-1..WIDTH as i32 - 1).contains(&exponent) {
        let integer = if exponent < 0 { 0 } else { exponent + 1 };
        let places = WIDTH as i32 - integer - 1 - i32::from(negative);
        if let Some(rounded) = value.round_to_scale(places, RoundingStrategy::MidpointAwayFromZero)
        {
            return plain_text(rounded, nls);
        }
    }
    let exponent_text = |exponent: i32| {
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("E{sign}{:02}", exponent.unsigned_abs())
    };
    let mut exponent = exponent;
    let places = WIDTH - 2 - usize::from(negative) - exponent_text(exponent).len();
    let mantissa =
        Decimal::try_from_parts(false, coefficient, exp - exponent).unwrap_or(Decimal::ZERO);
    let mut rounded =
        mantissa.round_dp_with_strategy(places as u32, RoundingStrategy::MidpointAwayFromZero);
    if rounded >= Decimal::TEN {
        rounded = Decimal::ONE;
        exponent += 1;
    }
    format!(
        "{}{}{}{}{}",
        if negative { "-" } else { "" },
        rounded.trunc(),
        nls.decimal,
        fraction_digits(rounded, places),
        exponent_text(exponent)
    )
}

/// The text of a binary number converted without a model.
pub(super) fn float_text(value: f64, single: bool, nls: &Nls) -> String {
    if value.is_nan() {
        return "Nan".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Inf" } else { "-Inf" }.into();
    }
    if value == 0.0 {
        return "0".into();
    }
    // Nine digits identify every single and seventeen every double.
    let text = format!("{value:.*e}", if single { 8 } else { 16 });
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let mantissa = mantissa.trim_end_matches('0');
    let mantissa = if mantissa.ends_with('.') {
        format!("{mantissa}0")
    } else {
        mantissa.to_string()
    };
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let sign = if exponent < 0 { '-' } else { '+' };
    format!(
        "{}E{sign}{:03}",
        mantissa.replace('.', &nls.decimal.to_string()),
        exponent.unsigned_abs()
    )
}

/// The number a text without a model stands for.
pub(super) fn parse_plain(text: &str, nls: &Nls) -> Result<Value, DbError> {
    let trimmed = text.trim();
    let body = trimmed.strip_prefix(['-', '+']).unwrap_or(trimmed);
    let acceptable = body.starts_with(|c: char| c.is_ascii_digit() || c == nls.decimal)
        && body.chars().any(|c| c.is_ascii_digit())
        && body
            .chars()
            .all(|c| c.is_ascii_digit() || c == nls.decimal || matches!(c, 'e' | 'E' | '+' | '-'));
    if !acceptable {
        return Err(invalid_number(text));
    }
    let canonical = trimmed.replace(nls.decimal, ".");
    match Decimal::parse_rounding(&canonical) {
        Ok(value) => Ok(number_value(value)),
        Err(trixdb_core::NumberError::Range) => Err(DbError::NumericOverflow {
            operation: "number conversion".into(),
        }),
        Err(_) => Err(invalid_number(text)),
    }
}

/// The binary number a text stands for; it knows the special values.
pub(super) fn parse_float(text: &str, single: bool, nls: &Nls) -> Result<Value, DbError> {
    let trimmed = text.trim();
    let (negative, name) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let special = match name.to_ascii_lowercase().as_str() {
        "inf" | "infinity" => Some(f64::INFINITY),
        "nan" => Some(f64::NAN),
        _ => None,
    };
    if let Some(value) = special {
        return Ok(Value::Float64(if negative { -value } else { value }));
    }
    let digits = name.trim_end_matches(['d', 'D', 'f', 'F']);
    let plausible = digits.len() == name.len()
        && digits.starts_with(|c: char| c.is_ascii_digit() || c == nls.decimal);
    let value = plausible
        .then(|| trimmed.replace(nls.decimal, ".").parse::<f64>().ok())
        .flatten()
        .ok_or_else(|| invalid_number(text))?;
    Ok(Value::Float64(if single {
        f64::from(value as f32)
    } else {
        value
    }))
}

/// `TO_NUMBER(text, model)`.
pub(super) fn parse(text: &str, model: &str, nls: &Nls) -> Result<Value, DbError> {
    let refuse = || invalid_number(text);
    let input = text.trim();
    let model = match parse_model(model)? {
        Model::Digits(model) => model,
        Model::Hex { width, .. } => {
            if input.is_empty() || input.len() > width {
                return Err(refuse());
            }
            let value = i128::from_str_radix(input, 16).map_err(|_| refuse())?;
            let value = Decimal::parse_rounding(&value.to_string()).map_err(|_| refuse())?;
            return Ok(number_value(value));
        }
        Model::Roman { .. } => return Err(refuse()),
        Model::Text { .. } => return Err(invalid_model()),
    };
    let mut rest = input;
    let mut negative = false;
    let mut take_sign = |rest: &mut &str, leading: bool| {
        let stripped = if leading {
            rest.strip_prefix(['-', '+'])
        } else {
            rest.strip_suffix(['-', '+'])
        };
        if let Some(stripped) = stripped {
            negative = if leading {
                rest.starts_with('-')
            } else {
                rest.ends_with('-')
            };
            *rest = stripped;
        }
    };
    match model.sign {
        Sign::Default | Sign::Leading => take_sign(&mut rest, true),
        Sign::Trailing | Sign::Minus => take_sign(&mut rest, false),
        Sign::Brackets => {
            if let Some(inner) = rest.strip_prefix('<').and_then(|r| r.strip_suffix('>')) {
                negative = true;
                rest = inner;
            }
        }
    }
    let currency = match model.currency {
        Currency::None => "",
        Currency::Dollar => "$",
        Currency::Local => &nls.currency,
        Currency::Iso => &nls.iso_currency,
        Currency::Dual => &nls.dual_currency,
    };
    rest = rest.strip_prefix(currency).unwrap_or(rest).trim();
    let (mantissa, exponent) = match rest.find(['e', 'E']) {
        Some(at) if model.exponent => (&rest[..at], &rest[at + 1..]),
        _ => (rest, "0"),
    };
    let point = if model.point == Some(true) {
        nls.decimal
    } else {
        '.'
    };
    let (integer, fraction) = match mantissa.split_once(point) {
        Some(_) if model.point.is_none() => return Err(refuse()),
        Some(parts) => parts,
        None => (mantissa, ""),
    };
    if fraction.len() > model.fraction.len() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return Err(refuse());
    }
    // Group characters stand exactly where the model has them.
    let mut digits = Vec::new();
    let mut slots = model.integer.iter().rev();
    for c in integer.chars().rev() {
        let slot = slots.next().ok_or_else(refuse)?;
        match slot {
            Slot::Nine | Slot::Zero if c.is_ascii_digit() => digits.push(c),
            Slot::Group if c == nls.group => {}
            Slot::Comma if c == ',' => {}
            _ => return Err(refuse()),
        }
    }
    if digits.is_empty() && fraction.is_empty() {
        return Err(refuse());
    }
    let integer: String = digits.into_iter().rev().collect();
    let sign = if negative { "-" } else { "" };
    let canonical = format!("{sign}0{integer}.{fraction}0e{exponent}");
    Decimal::parse_rounding(&canonical)
        .map(number_value)
        .map_err(|_| refuse())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(value: &str, model: &str) -> String {
        format(
            Decimal::parse_rounding(value).unwrap(),
            model,
            &Nls::default(),
        )
        .unwrap()
    }

    // Expectations from Oracle 23 Free.
    #[test]
    fn models_format_as_the_reference_does() {
        for (value, model, expected) in [
            ("1234.5", "9999.99", " 1234.50"),
            ("-1234.5", "9999.99", "-1234.50"),
            ("0.5", "999.99", "    .50"),
            ("0.5", "990.99", "   0.50"),
            ("12345", "999", "####"),
            ("1234", "FM9999.99", "1234."),
            ("-5", "999MI", "  5-"),
            ("5", "999PR", "   5 "),
            ("-5", "999PR", "  <5>"),
            ("-5", "S999", "  -5"),
            ("5", "999S", "  5+"),
            ("-1234.5", "$9,999.99", "-$1,234.50"),
            ("1234.5", "9.99EEEE", "  1.23E+03"),
            ("255", "0XXX", " 00FF"),
            ("255", "xxxx", "   ff"),
            ("-1", "XX", "###"),
            ("12", "FMRN", "XII"),
            ("12.3", "999V99", "  1230"),
            ("5", "9909", "   05"),
            ("5", "0,999", " 0,005"),
            ("-0.4", "FM990", "-0"),
        ] {
            assert_eq!(shown(value, model), expected, "{value} {model}");
        }
        for model in ["abc", "9.9.9", "$$9", "S9S"] {
            assert!(
                format(Decimal::ONE, model, &Nls::default()).is_err(),
                "{model}"
            );
        }
    }

    #[test]
    fn default_texts_take_at_most_forty_characters() {
        let nls = Nls::default();
        for (value, expected) in [
            ("0.5", ".5"),
            ("-0.5", "-.5"),
            ("1e10", "10000000000"),
            ("1.23e50", "1.2300000000000000000000000000000000E+50"),
            ("-1.23e-50", "-1.230000000000000000000000000000000E-50"),
            ("1e-100", "1.000000000000000000000000000000000E-100"),
            (
                "12345678901234567890123456789012345678901",
                "1.2345678901234567890123456789012346E+40",
            ),
        ] {
            let value = Decimal::parse_rounding(value).unwrap();
            assert_eq!(default_text(value, &nls), expected);
        }
        let third = Decimal::ONE / Decimal::from(3);
        assert_eq!(default_text(third, &nls), format!(".{}", "3".repeat(39)));
        assert_eq!(float_text(1.1, false, &nls), "1.1000000000000001E+000");
        assert_eq!(float_text(f64::from(1.1f32), true, &nls), "1.10000002E+000");
        assert_eq!(float_text(100.0, false, &nls), "1.0E+002");
    }

    #[test]
    fn text_converts_only_where_the_model_fits() {
        let nls = Nls::default();
        assert_eq!(
            parse("$1,234.50", "$9,999.99", &nls).unwrap(),
            Value::Decimal("1234.5".parse().unwrap())
        );
        assert_eq!(parse("<5>", "9PR", &nls).unwrap(), Value::Int64(-5));
        assert_eq!(parse("FF", "XX", &nls).unwrap(), Value::Int64(255));
        assert_eq!(parse("1.5E3", "9.9EEEE", &nls).unwrap(), Value::Int64(1500));
        for (text, model) in [
            ("1234.50", "9,999.99"),
            ("12345", "999"),
            ("12.345", "99.99"),
            ("x", "9"),
            ("GG", "XX"),
        ] {
            assert!(parse(text, model, &nls).is_err(), "{text} {model}");
        }
        for text in ["1 2", "1.2.3", "0x10", "1e", "-", ".", "1d", ""] {
            assert!(parse_plain(text, &nls).is_err(), "{text:?}");
        }
        assert_eq!(parse_plain(" 1e3 ", &nls).unwrap(), Value::Int64(1000));
    }
}

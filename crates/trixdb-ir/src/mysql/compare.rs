//! How MySQL compares: the common type of two operands, and the collation two
//! texts are compared under.

use std::cmp::Ordering;

use trixdb_core::{CharsetId, CollationId, DbError, Value};

use super::convert::{self, DateRules};
use super::json::Json;
use super::temporal::Fields;
use super::{Class, Env, Ty, coercibility, error};

type Result<T> = std::result::Result<T, DbError>;

/// The type two operands are compared as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareMode {
    Int,
    Decimal,
    Real,
    Text(CollationId),
    /// Dates and datetimes; a time of day takes today's date.
    DateTime,
    Time,
    Json,
    /// Chosen when the operands have values, whose types were not known before.
    Dynamic,
}

/// Choose the collation of an operation over texts. `comparing` refuses a
/// choice that is not settled.
pub fn aggregate_collation(
    operation: &str,
    types: &[Ty],
    connection: CollationId,
    comparing: bool,
) -> Result<(CollationId, u8)> {
    // Numbers and NULL take the collation of the texts beside them.
    let texts: Vec<&Ty> = types
        .iter()
        .filter(|ty| ty.coercibility < coercibility::NUMERIC)
        .collect();
    let Some((first, rest)) = texts.split_first() else {
        return Ok((connection, coercibility::LITERAL));
    };
    let (mut collation, mut strength) = (first.collation, first.coercibility);
    let illegal = || {
        let name = |value: u8| match value {
            0 => "EXPLICIT",
            1 => "NONE",
            2 => "IMPLICIT",
            3 => "SYSCONST",
            4 => "COERCIBLE",
            5 => "NUMERIC",
            _ => "IGNORABLE",
        };
        let shown: Vec<String> = types
            .iter()
            .map(|ty| format!("({},{})", ty.collation.name(), name(ty.coercibility)))
            .collect();
        match shown.as_slice() {
            [a, b] => error(
                1267,
                format!("Illegal mix of collations {a} and {b} for operation '{operation}'"),
            ),
            [a, b, c] => error(
                1270,
                format!("Illegal mix of collations {a}, {b}, {c} for operation '{operation}'"),
            ),
            _ => error(
                1271,
                format!("Illegal mix of collations for operation '{operation}'"),
            ),
        }
    };
    let mut unsettled = false;
    for other in rest {
        let (theirs, weaker) = (other.collation, other.coercibility);
        let (ours_set, theirs_set) = (collation.charset(), theirs.charset());
        if ours_set != theirs_set {
            if collation == CollationId::BINARY {
                if strength > weaker {
                    (collation, strength) = (theirs, weaker);
                }
            } else if theirs == CollationId::BINARY {
                if weaker <= strength {
                    (collation, strength) = (theirs, weaker);
                }
            } else if is_superset(ours_set, strength, theirs_set, weaker) {
            } else if is_superset(theirs_set, weaker, ours_set, strength) {
                (collation, strength) = (theirs, weaker);
            } else if strength < weaker && weaker >= coercibility::SYSTEM {
            } else if weaker < strength && strength >= coercibility::SYSTEM {
                (collation, strength) = (theirs, weaker);
            } else {
                return Err(illegal());
            }
        } else if weaker < strength {
            (collation, strength) = (theirs, weaker);
            unsettled = false;
        } else if weaker == strength && collation != theirs {
            if strength == coercibility::EXPLICIT {
                return Err(illegal());
            }
            if collation.is_binary() {
            } else if theirs.is_binary() {
                collation = theirs;
            } else {
                collation = collation.charset().binary_collation();
                unsettled = true;
            }
        }
    }
    if unsettled {
        if comparing {
            return Err(illegal());
        }
        strength = coercibility::NONE;
    }
    Ok((collation, strength))
}

/// Whether text of `other` converts to `set` without asking.
fn is_superset(set: CharsetId, strength: u8, other: CharsetId, weaker: u8) -> bool {
    set.is_unicode()
        && (strength < weaker
            || strength == weaker
                && (!other.is_unicode()
                    || set.max_bytes() > other.max_bytes() && other == CharsetId::UTF8MB3))
}

/// The way `a` and `b` compare. `constants` says which of them are constant.
pub fn compare_mode(
    operation: &str,
    a: &Ty,
    b: &Ty,
    constants: (bool, bool),
    connection: CollationId,
) -> Result<CompareMode> {
    if a.class == Class::Json || b.class == Class::Json {
        return Ok(CompareMode::Json);
    }
    let dated = |ty: &Ty| matches!(ty.class, Class::Date | Class::DateTime);
    match (dated(a), dated(b)) {
        (true, true) => return Ok(CompareMode::DateTime),
        (true, false) if b.class == Class::Time => return Ok(CompareMode::DateTime),
        (false, true) if a.class == Class::Time => return Ok(CompareMode::DateTime),
        (true, false) if b.class == Class::Str && constants.1 => return Ok(CompareMode::DateTime),
        (false, true) if a.class == Class::Str && constants.0 => return Ok(CompareMode::DateTime),
        _ => {}
    }
    if a.class == Class::Time && (b.class == Class::Time || b.class == Class::Str && constants.1)
        || b.class == Class::Time && a.class == Class::Str && constants.0
    {
        return Ok(CompareMode::Time);
    }
    let text = |ty: &Ty| {
        ty.is_textual() || ty.is_temporal() || matches!(ty.class, Class::Null | Class::Geometry)
    };
    if text(a) && text(b) {
        let (collation, _) = aggregate_collation(operation, &[*a, *b], connection, true)?;
        return Ok(CompareMode::Text(collation));
    }
    Ok(number_mode([a, b].into_iter()))
}

/// The numeric type operands compare as.
fn number_mode<'a>(types: impl Iterator<Item = &'a Ty>) -> CompareMode {
    let mut mode = CompareMode::Int;
    for ty in types {
        match ty.class {
            Class::Int | Class::Year | Class::Bit | Class::Null => {}
            Class::Decimal if mode == CompareMode::Int => mode = CompareMode::Decimal,
            Class::Decimal => {}
            // A hexadecimal literal is a number beside one.
            Class::Str if ty.is_binary_text() && ty.coercibility == coercibility::LITERAL => {}
            _ => return CompareMode::Real,
        }
    }
    mode
}

/// The way several operands compare at once, as `BETWEEN`, `GREATEST` and
/// `LEAST` do.
pub fn common_mode(
    operation: &str,
    types: &[Ty],
    constants: &[bool],
    connection: CollationId,
) -> Result<CompareMode> {
    if types.iter().any(|ty| ty.class == Class::Json) {
        return Ok(CompareMode::Json);
    }
    let dated = |ty: &Ty| matches!(ty.class, Class::Date | Class::DateTime);
    let convertible = types.iter().zip(constants).all(|(ty, constant)| {
        ty.is_temporal() || ty.class == Class::Null || ty.class == Class::Str && *constant
    });
    if convertible && types.iter().any(dated) {
        return Ok(CompareMode::DateTime);
    }
    if convertible && types.iter().any(|ty| ty.class == Class::Time) {
        return Ok(CompareMode::Time);
    }
    if types.iter().all(|ty| {
        ty.is_textual() || ty.is_temporal() || matches!(ty.class, Class::Null | Class::Geometry)
    }) {
        let (collation, _) = aggregate_collation(operation, types, connection, true)?;
        return Ok(CompareMode::Text(collation));
    }
    Ok(number_mode(types.iter()))
}

/// Compare two values; `None` when either is NULL.
pub fn compare(
    mode: CompareMode,
    (a, a_ty): (&Value, &Ty),
    (b, b_ty): (&Value, &Ty),
    env: &Env,
) -> Result<Option<Ordering>> {
    if a.is_null() || b.is_null() {
        return Ok(None);
    }
    let mode = match mode {
        CompareMode::Dynamic => {
            compare_mode("=", a_ty, b_ty, (true, true), env.connection_collation)?
        }
        mode => mode,
    };
    Ok(match mode {
        CompareMode::Int => {
            let (a, b) = (
                convert::to_int(a, a_ty, env)?,
                convert::to_int(b, b_ty, env)?,
            );
            a.zip(b).map(|(a, b)| a.cmp(&b))
        }
        CompareMode::Decimal => {
            let a = convert::to_decimal(a, a_ty, env)?;
            let b = convert::to_decimal(b, b_ty, env)?;
            a.zip(b).map(|(a, b)| a.cmp(&b))
        }
        CompareMode::Real => {
            let a = convert::to_double(a, a_ty, env)?;
            let b = convert::to_double(b, b_ty, env)?;
            a.zip(b)
                .map(|(a, b)| a.partial_cmp(&b).unwrap_or(Ordering::Equal))
        }
        CompareMode::Text(collation) => Some(compare_texts(collation, (a, a_ty), (b, b_ty))),
        CompareMode::DateTime => {
            let (Some(a), Some(b)) = (instant(a, a_ty, b_ty, env)?, instant(b, b_ty, a_ty, env)?)
            else {
                return Ok(None);
            };
            Some(a.packed().cmp(&b.packed()))
        }
        CompareMode::Time => {
            let a = convert::to_time(a, a_ty, env)?;
            let b = convert::to_time(b, b_ty, env)?;
            a.zip(b).map(|(a, b)| a.to_time().cmp(&b.to_time()))
        }
        CompareMode::Json => Some(Json::of(a, a_ty)?.order(&Json::of(b, b_ty)?)),
        CompareMode::Dynamic => None,
    })
}

/// An operand of a date comparison. Text that is no date is an error, which
/// names the type of the other side.
fn instant(value: &Value, ty: &Ty, other: &Ty, env: &Env) -> Result<Option<Fields>> {
    if let Value::Varchar(text) = value
        && ty.class == Class::Str
    {
        let kind = match other.class {
            Class::Date => "DATE",
            _ => "DATETIME",
        };
        let parsed = super::temporal::parse_datetime(text)
            .filter(|parsed| DateRules::fuzzy().accepts(&parsed.fields));
        let Some(parsed) = parsed else {
            return Err(error(1525, format!("Incorrect {kind} value: '{text}'")));
        };
        if parsed.offset.is_none() {
            if parsed.truncated {
                env.warn(
                    1292,
                    format!("Truncated incorrect datetime value: '{text}'"),
                )?;
            }
            return Ok(Some(parsed.fields));
        }
    }
    Ok(convert::to_datetime(value, ty, DateRules::fuzzy(), env)?
        .map(|f| f.as_datetime(env.today())))
}

pub fn compare_texts(
    collation: CollationId,
    (a, a_ty): (&Value, &Ty),
    (b, b_ty): (&Value, &Ty),
) -> Ordering {
    if collation == CollationId::BINARY {
        return convert::to_bytes(a, a_ty)
            .unwrap_or_default()
            .cmp(&convert::to_bytes(b, b_ty).unwrap_or_default());
    }
    match (a, b) {
        (Value::Varchar(a), Value::Varchar(b)) => collation.compare(a, b),
        _ => collation.compare(
            &convert::to_text(a, a_ty).unwrap_or_default(),
            &convert::to_text(b, b_ty).unwrap_or_default(),
        ),
    }
}

/// Match `text` against a `LIKE` pattern, character by character.
pub fn like(text: &str, pattern: &str, escape: Option<char>, collation: CollationId) -> bool {
    // The common contains predicate needs no pattern or character buffers.
    // Keep character-wise collation equality, including for case-insensitive
    // collations. Escapes and other wildcards use the general matcher.
    if escape != Some('%')
        && text.is_ascii()
        && pattern.is_ascii()
        && let Some(literal) = pattern.strip_prefix('%').and_then(|p| p.strip_suffix('%'))
        && !literal.contains(['%', '_'])
        && !escape.is_some_and(|c| literal.contains(c))
    {
        if literal.is_empty() {
            return true;
        }
        return text.as_bytes().windows(literal.len()).any(|window| {
            window
                .iter()
                .zip(literal.bytes())
                .all(|(a, b)| collation.same_character(*a as char, b as char))
        });
    }
    like_general(text, pattern, escape, collation)
}

fn like_general(text: &str, pattern: &str, escape: Option<char>, collation: CollationId) -> bool {
    #[derive(Clone, Copy)]
    enum Item {
        One(char),
        AnyOne,
        AnyRun,
    }
    let mut items = Vec::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        items.push(match c {
            c if Some(c) == escape => match chars.next() {
                Some(next) => Item::One(next),
                // An escape at the end stands for itself.
                None => Item::One(c),
            },
            '%' => Item::AnyRun,
            '_' => Item::AnyOne,
            c => Item::One(c),
        });
    }
    let text: Vec<char> = text.chars().collect();
    let (mut t, mut p) = (0, 0);
    let mut retry: Option<(usize, usize)> = None;
    while t < text.len() {
        match items.get(p) {
            Some(Item::AnyRun) => {
                retry = Some((p, t));
                p += 1;
                continue;
            }
            Some(Item::AnyOne) => {
                (t, p) = (t + 1, p + 1);
                continue;
            }
            Some(Item::One(c)) if collation.same_character(*c, text[t]) => {
                (t, p) = (t + 1, p + 1);
                continue;
            }
            _ => {}
        }
        match retry {
            Some((star, from)) => {
                retry = Some((star, from + 1));
                (p, t) = (star + 1, from + 1);
            }
            None => return false,
        }
    }
    items[p..].iter().all(|item| matches!(item, Item::AnyRun))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: CollationId = CollationId::UTF8MB4_0900_AI_CI;

    #[test]
    fn contains_fast_path_matches_general_like() {
        for collation in [
            DEFAULT,
            CollationId::UTF8MB4_BIN,
            CollationId::UTF8MB4_GENERAL_CI,
        ] {
            for text in [
                "", "ABC", "abc ", "a\0b", "a%b", "a_b", "ábc", "ß", "abcabc",
            ] {
                for pattern in [
                    "%", "%%", "%a%", "%AB%", "%bc %", "%a\0b%", "%a_b%", "%a\\%b%", "%á%", "%ß%",
                    "%abc%%",
                ] {
                    for escape in [None, Some('\\'), Some('%'), Some('_'), Some('a')] {
                        assert_eq!(
                            like(text, pattern, escape, collation),
                            like_general(text, pattern, escape, collation),
                            "{text:?} {pattern:?} {escape:?} {}",
                            collation.name()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn like_matches_by_weight() {
        assert!(like("Ação", "ac%", Some('\\'), DEFAULT));
        assert!(like("a%b", "a\\%b", Some('\\'), DEFAULT));
        assert!(!like("axb", "a\\%b", Some('\\'), DEFAULT));
        assert!(like("", "%", Some('\\'), DEFAULT));
        assert!(!like("ß", "ss", Some('\\'), DEFAULT));
        assert!(like("abcabd", "%abd", Some('\\'), DEFAULT));
        assert!(!like("A", "a", Some('\\'), CollationId::UTF8MB4_BIN));
    }

    #[test]
    fn the_stronger_collation_wins() {
        let text =
            |name: &str, strength| Ty::text(1, CollationId::from_name(name).unwrap(), strength);
        let choose = |a: Ty, b: Ty| aggregate_collation("=", &[a, b], DEFAULT, true);
        let column = text("utf8mb4_general_ci", 2);
        assert_eq!(
            choose(column, text("utf8mb4_0900_ai_ci", 4)).unwrap().0,
            CollationId::UTF8MB4_GENERAL_CI
        );
        assert!(choose(column, text("utf8mb4_0900_ai_ci", 2)).is_err());
        assert!(choose(text("utf8mb4_bin", 0), text("utf8mb4_0900_ai_ci", 0)).is_err());
        assert_eq!(
            choose(column, text("latin1_swedish_ci", 2)).unwrap().0,
            CollationId::UTF8MB4_GENERAL_CI
        );
        assert_eq!(
            choose(column, text("utf8mb4_bin", 2)).unwrap().0,
            CollationId::UTF8MB4_BIN
        );
    }

    #[test]
    fn operands_choose_their_comparison() {
        let mode = |a, b| compare_mode("=", &a, &b, (false, true), DEFAULT).unwrap();
        let text = Ty::text(3, DEFAULT, 4);
        assert_eq!(mode(Ty::INT, text), CompareMode::Real);
        assert_eq!(mode(Ty::INT, Ty::decimal(3, 1)), CompareMode::Decimal);
        assert_eq!(mode(Ty::DATE, text), CompareMode::DateTime);
        assert_eq!(mode(text, text), CompareMode::Text(DEFAULT));
        assert_eq!(mode(Ty::JSON, Ty::INT), CompareMode::Json);
        assert_eq!(mode(Ty::DATE, Ty::INT), CompareMode::Real);
    }
}

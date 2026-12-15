//! MySQL-only builtin function names, lookup and signatures (G14.B).
//!
//! The frontend owns which spellings exist, their arity and their evaluation
//! policy. The engine keeps the typed evaluator for the closed [`Basic`]
//! operation set so the shared expression evaluator stays dialect-free.

/// Evaluation metadata shared by frontend function registries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionSignature {
    pub min_args: usize,
    pub max_args: usize,
    /// Arguments are evaluated eagerly in source order.
    pub strict_args: bool,
    /// Same inputs/clock yield the same result.
    pub deterministic: bool,
    /// Reads the statement clock.
    pub reads_clock: bool,
    /// May raise/write outside pure value production.
    pub has_effects: bool,
}

impl FunctionSignature {
    pub const fn pure(min_args: usize, max_args: usize) -> Self {
        Self {
            min_args,
            max_args,
            strict_args: true,
            deterministic: true,
            reads_clock: false,
            has_effects: false,
        }
    }
}

/// The everyday MySQL scalar operations whose spelling and arity are owned by
/// the MySQL frontend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basic {
    CharLength,
    Repeat,
    Space,
    Hex,
    Unhex,
    Bin,
    Oct,
    Ord,
    Locate,
    InsertStr,
    SubstringIndex,
    Strcmp,
    Quote,
    Elt,
    Field,
    FindInSet,
    ConcatWs,
    Truncate,
    Exp,
    Ln,
    Log,
    Log10,
    Log2,
    Sin,
    Cos,
    Tan,
    Atan,
    Atan2,
    Pi,
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
    DayOfWeek,
    WeekDay,
    DayOfYear,
    DayName,
    MonthName,
    Quarter,
    Date,
    ToDays,
    FromDays,
    TimeToSec,
    MakeDate,
}

/// Resolve a MySQL builtin spelling to its closed operation and signature.
pub fn lookup_basic(name: &str) -> Option<(Basic, FunctionSignature)> {
    use Basic::*;
    let (func, min, max) = match name {
        "CHAR_LENGTH" | "CHARACTER_LENGTH" => (CharLength, 1, 1),
        "REPEAT" => (Repeat, 2, 2),
        "SPACE" => (Space, 1, 1),
        "HEX" => (Hex, 1, 1),
        "UNHEX" => (Unhex, 1, 1),
        "BIN" => (Bin, 1, 1),
        "OCT" => (Oct, 1, 1),
        "ORD" => (Ord, 1, 1),
        "LOCATE" => (Locate, 2, 3),
        "INSERT" => (InsertStr, 4, 4),
        "SUBSTRING_INDEX" => (SubstringIndex, 3, 3),
        "STRCMP" => (Strcmp, 2, 2),
        "QUOTE" => (Quote, 1, 1),
        "ELT" => (Elt, 2, usize::MAX),
        "FIELD" => (Field, 2, usize::MAX),
        "FIND_IN_SET" => (FindInSet, 2, 2),
        "CONCAT_WS" => (ConcatWs, 2, usize::MAX),
        "TRUNCATE" => (Truncate, 2, 2),
        "EXP" => (Exp, 1, 1),
        "LN" => (Ln, 1, 1),
        "LOG" => (Log, 1, 2),
        "LOG10" => (Log10, 1, 1),
        "LOG2" => (Log2, 1, 1),
        "SIN" => (Sin, 1, 1),
        "COS" => (Cos, 1, 1),
        "TAN" => (Tan, 1, 1),
        "ATAN" => (Atan, 1, 1),
        "ATAN2" => (Atan2, 2, 2),
        "PI" => (Pi, 0, 0),
        "YEAR" => (Year, 1, 1),
        "MONTH" => (Month, 1, 1),
        "DAY" | "DAYOFMONTH" => (Day, 1, 1),
        "HOUR" => (Hour, 1, 1),
        "MINUTE" => (Minute, 1, 1),
        "SECOND" => (Second, 1, 1),
        "DAYOFWEEK" => (DayOfWeek, 1, 1),
        "WEEKDAY" => (WeekDay, 1, 1),
        "DAYOFYEAR" => (DayOfYear, 1, 1),
        "DAYNAME" => (DayName, 1, 1),
        "MONTHNAME" => (MonthName, 1, 1),
        "QUARTER" => (Quarter, 1, 1),
        "DATE" => (Date, 1, 1),
        "TO_DAYS" => (ToDays, 1, 1),
        "FROM_DAYS" => (FromDays, 1, 1),
        "TIME_TO_SEC" => (TimeToSec, 1, 1),
        "MAKEDATE" => (MakeDate, 2, 2),
        _ => return None,
    };
    Some((func, FunctionSignature::pure(min, max)))
}

/// Arity helper kept for callers that only need the contract.
pub fn lookup(name: &str) -> Option<(Basic, usize, usize)> {
    lookup_basic(name).map(|(func, sig)| (func, sig.min_args, sig.max_args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mysql_frontend_owns_spelling_and_arity() {
        let (func, sig) = lookup_basic("CHARACTER_LENGTH").unwrap();
        assert_eq!(func, Basic::CharLength);
        assert_eq!((sig.min_args, sig.max_args), (1, 1));
        assert!(lookup_basic("NVL").is_none());
        let (_, sig) = lookup_basic("ELT").unwrap();
        assert_eq!(sig.max_args, usize::MAX);
    }
}

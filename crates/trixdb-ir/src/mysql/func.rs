//! The functions and operators of MySQL, their names, and the types of their
//! results.

use trixdb_core::{CharsetId, CollationId, DbError};

use super::compare::{CompareMode, aggregate_collation};
use super::temporal::Unit;
use super::{Class, NOT_FIXED, Ty, coercibility, error};
use crate::CompareOp;
use crate::expr::Produces;

type Result<T> = std::result::Result<T, DbError>;

/// A resolved call: what to do, and the type of what comes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    pub func: Func,
    pub ty: Ty,
    /// The call was written in a deprecated or variant spelling.
    flag: bool,
}

impl Call {
    pub fn new(func: Func, ty: Ty) -> Self {
        Self {
            func,
            ty,
            flag: false,
        }
    }

    pub fn flagged(mut self, flag: bool) -> Self {
        self.flag = flag;
        self
    }

    pub fn name_flag(&self) -> bool {
        self.flag
    }

    /// Whether the result is fixed for a statement but not beyond it.
    pub fn reads_statement(&self) -> bool {
        matches!(
            self.func,
            Func::Now
                | Func::UtcNow
                | Func::CurDate
                | Func::UtcDate
                | Func::CurTime
                | Func::UtcTime
        ) || self.func == Func::UnixTimestamp && self.flag
    }

    /// Whether equal arguments may give unequal results, or the call does
    /// something besides returning a value.
    pub fn is_volatile(&self) -> bool {
        matches!(
            self.func,
            Func::Rand
                | Func::Uuid
                | Func::UuidShort
                | Func::RandomBytes
                | Func::Sleep
                | Func::NamedLock(_)
                | Func::SysDate
                | Func::Benchmark
                | Func::Variable
                | Func::AssignVariable
                | Func::SetInsertId
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Func {
    // Type changes
    /// The argument under the type of the call, its value untouched.
    Typed,
    /// `CAST` to the type of the call.
    Cast,
    CastJson,
    /// `CONVERT(x USING charset)`.
    ConvertUsing,
    /// A `TIMESTAMP` column, an instant, as the session reads it.
    LocalTime,

    // Operators
    Add,
    Sub,
    Mul,
    Div,
    IntDiv,
    Mod,
    Neg,
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    ShiftLeft,
    ShiftRight,
    /// The argument as TRUE, FALSE or NULL.
    Truth,
    Not,
    Xor,
    Compare(CompareOp, CompareMode),
    NullSafeEqual(CompareMode),
    Between {
        negated: bool,
        mode: CompareMode,
    },
    In {
        negated: bool,
    },
    Like {
        negated: bool,
        escape: Option<char>,
        collation: CollationId,
    },
    LikeEscape {
        negated: bool,
        collation: CollationId,
    },

    // Control flow
    If,
    IfNull,
    NullIf(CompareMode),
    Coalesce,
    Greatest(CompareMode),
    Least(CompareMode),
    Interval,
    IsNull,
    Elt,
    Field,

    // Numbers
    Abs,
    Ceil,
    Floor,
    Round,
    Truncate,
    Sign,
    Sqrt,
    Pow,
    Exp,
    Ln,
    Log,
    Log2,
    Log10,
    Sin,
    Cos,
    Tan,
    Cot,
    Asin,
    Acos,
    Atan,
    Degrees,
    Radians,
    Pi,
    Rand,
    Crc32,
    Conv,
    Bin,
    Oct,
    BitCount,
    Format,
    FormatBytes,
    FormatPicoTime,

    // Text
    Ascii,
    Ord,
    CharFn,
    CharLength,
    Length,
    BitLength,
    Concat,
    ConcatWs,
    Upper,
    Lower,
    Left,
    Right,
    Substring,
    SubstringIndex,
    Locate,
    Lpad,
    Rpad,
    Trim,
    TrimLeading,
    TrimTrailing,
    Repeat,
    Space,
    Replace,
    Reverse,
    Insert,
    Strcmp(CollationId),
    FindInSet,
    Hex,
    Unhex,
    Quote,
    Soundex,
    ExportSet,
    MakeSet,
    ToBase64,
    FromBase64,
    WeightString,
    Charset,
    Collation,
    Coercibility,
    LoadFile,
    RegexpLike(bool),
    RegexpInstr,
    RegexpReplace,
    RegexpSubstr,

    // Hashes, identifiers and addresses
    Md5,
    Sha1,
    Sha2,
    AesEncrypt,
    AesDecrypt,
    RandomBytes,
    Compress,
    Uncompress,
    UncompressedLength,
    StatementDigest,
    StatementDigestText,
    PasswordStrength,
    Uuid,
    UuidShort,
    UuidToBin,
    BinToUuid,
    IsUuid,
    InetAton,
    InetNtoa,
    Inet6Aton,
    Inet6Ntoa,
    IsIpv4,
    IsIpv6,
    IsIpv4Compat,
    IsIpv4Mapped,

    // Dates and times
    Now,
    UtcNow,
    SysDate,
    CurDate,
    UtcDate,
    CurTime,
    UtcTime,
    DateAdd {
        unit: Unit,
        negative: bool,
    },
    DateDiff,
    TimestampDiff(Unit),
    Extract(Unit),
    Date,
    Time,
    Timestamp,
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
    Microsecond,
    Quarter,
    DayName,
    MonthName,
    DayOfWeek,
    WeekDay,
    DayOfYear,
    Week,
    WeekOfYear,
    YearWeek,
    LastDay,
    ToDays,
    ToSeconds,
    FromDays,
    MakeDate,
    MakeTime,
    SecToTime,
    TimeToSec,
    AddTime {
        negative: bool,
    },
    TimeDiff,
    PeriodAdd,
    PeriodDiff,
    UnixTimestamp,
    FromUnixtime,
    ConvertTz,
    DateFormat,
    TimeFormat,
    StrToDate,
    GetFormat,

    // JSON
    JsonArray,
    JsonObject,
    JsonQuote,
    JsonUnquote,
    JsonExtract,
    JsonValid,
    JsonType,
    JsonDepth,
    JsonLength,
    JsonKeys,
    JsonContains,
    JsonContainsPath,
    JsonOverlaps,
    JsonSearch,
    JsonSet,
    JsonInsert,
    JsonReplace,
    JsonRemove,
    JsonArrayAppend,
    JsonArrayInsert,
    JsonMergePreserve,
    JsonMergePatch,
    JsonPretty,
    JsonStorageSize,
    JsonStorageFree,
    JsonSchemaValid,
    JsonSchemaValidationReport,
    JsonValue,
    MemberOf,

    // Others
    Sleep,
    NamedLock(super::NamedLockOp),
    Benchmark,
    AnyValue,
    /// Several values as one key; NULL when any of them is.
    RowKey,
    /// A value as a JSON document of its own.
    JsonItem,
    /// `@name`, the name being the first argument.
    Variable,
    /// `@@name`, bound to its session value at compile time. The value is
    /// carried as the first argument while retaining MySQL's nullable result
    /// metadata.
    SystemVariable,
    /// `@name := value`.
    AssignVariable,
    /// `LAST_INSERT_ID(value)`.
    SetInsertId,
    NameConst,
    /// Documents searched for words, see the full-text module of the engine.
    Match {
        mode: MatchMode,
        table: u32,
        index: u32,
    },
    ExtractValue,
    UpdateXml,
    Geo(super::geometry::Geo),
}

impl Func {
    /// How the server describes the result for arguments that are `NOT NULL`.
    pub fn produces(self) -> Produces {
        use Func::*;
        match self {
            NullSafeEqual(_) | IsNull | Interval | Pi | Rand | UuidShort | Now | UtcNow
            | SysDate | CurDate | UtcDate | CurTime | UtcTime | Sleep | Field | Coercibility
            | SetInsertId => Produces::NeverNull,
            Coalesce | IfNull => Produces::NullFromAll,
            // MySQL 8.4 reports comparison and LIKE predicates as nullable
            // even when both operands are literals.
            Compare(..) | Like { .. } | LikeEscape { .. } => Produces::Nullable,
            Cast | ConvertUsing => Produces::NullFromAny,
            Typed
            | SystemVariable
            | LocalTime
            | Add
            | Sub
            | Mul
            | Neg
            | BitAnd
            | BitOr
            | BitXor
            | BitNot
            | ShiftLeft
            | ShiftRight
            | Truth
            | Not
            | Xor
            | Between { .. }
            | In { .. }
            | RegexpLike(_)
            | RegexpInstr
            | Greatest(_)
            | Least(_)
            | Abs
            | Ceil
            | Floor
            | Round
            | Truncate
            | Sign
            | Degrees
            | Radians
            | Crc32
            | BitCount
            | Ascii
            | Ord
            | CharLength
            | Length
            | BitLength
            | Locate
            | Strcmp(_)
            | FindInSet
            | MakeSet
            | UncompressedLength
            | IsIpv4
            | IsIpv6
            | IsIpv4Compat
            | IsIpv4Mapped
            | FromDays
            | PeriodAdd
            | PeriodDiff
            | UnixTimestamp
            | JsonOverlaps
            | MemberOf
            | AnyValue => Produces::NullFromAny,
            _ => Produces::Nullable,
        }
    }
}

/// The search modifier of `MATCH ... AGAINST`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchMode {
    NaturalLanguage,
    Expansion,
    Boolean,
}

/// A function name with the argument counts it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signature {
    pub func: Func,
    pub min: usize,
    pub max: usize,
}

const ANY: usize = usize::MAX;

macro_rules! functions {
    ($($name:literal $func:expr, $min:expr, $max:expr;)*) => {
        const FUNCTIONS: &[(&str, Func, usize, usize)] = &[$(($name, $func, $min, $max)),*];
    };
}

functions! {
    "ABS" Func::Abs, 1, 1;
    "ACOS" Func::Acos, 1, 1;
    "ADDTIME" Func::AddTime { negative: false }, 2, 2;
    "AES_DECRYPT" Func::AesDecrypt, 2, 6;
    "AES_ENCRYPT" Func::AesEncrypt, 2, 6;
    "ANY_VALUE" Func::AnyValue, 1, 1;
    "ASCII" Func::Ascii, 1, 1;
    "ASIN" Func::Asin, 1, 1;
    "ATAN" Func::Atan, 1, 2;
    "ATAN2" Func::Atan, 1, 2;
    "BENCHMARK" Func::Benchmark, 2, 2;
    "BIN" Func::Bin, 1, 1;
    "BIN_TO_UUID" Func::BinToUuid, 1, 2;
    "BIT_COUNT" Func::BitCount, 1, 1;
    "BIT_LENGTH" Func::BitLength, 1, 1;
    "CEIL" Func::Ceil, 1, 1;
    "CEILING" Func::Ceil, 1, 1;
    "CHAR" Func::CharFn, 1, ANY;
    "CHARACTER_LENGTH" Func::CharLength, 1, 1;
    "CHARSET" Func::Charset, 1, 1;
    "CHAR_LENGTH" Func::CharLength, 1, 1;
    "COALESCE" Func::Coalesce, 1, ANY;
    "COERCIBILITY" Func::Coercibility, 1, 1;
    "COLLATION" Func::Collation, 1, 1;
    "COMPRESS" Func::Compress, 1, 1;
    "CONCAT" Func::Concat, 1, ANY;
    "CONCAT_WS" Func::ConcatWs, 2, ANY;
    "CONV" Func::Conv, 3, 3;
    "CONVERT_TZ" Func::ConvertTz, 3, 3;
    "COS" Func::Cos, 1, 1;
    "COT" Func::Cot, 1, 1;
    "CRC32" Func::Crc32, 1, 1;
    "DATE" Func::Date, 1, 1;
    "DATEDIFF" Func::DateDiff, 2, 2;
    "DATE_FORMAT" Func::DateFormat, 2, 2;
    "DAY" Func::Day, 1, 1;
    "DAYNAME" Func::DayName, 1, 1;
    "DAYOFMONTH" Func::Day, 1, 1;
    "DAYOFWEEK" Func::DayOfWeek, 1, 1;
    "DAYOFYEAR" Func::DayOfYear, 1, 1;
    "DEGREES" Func::Degrees, 1, 1;
    "ELT" Func::Elt, 2, ANY;
    "EXP" Func::Exp, 1, 1;
    "EXPORT_SET" Func::ExportSet, 3, 5;
    "EXTRACTVALUE" Func::ExtractValue, 2, 2;
    "FIELD" Func::Field, 2, ANY;
    "FIND_IN_SET" Func::FindInSet, 2, 2;
    "FLOOR" Func::Floor, 1, 1;
    "FORMAT" Func::Format, 2, 3;
    "FORMAT_BYTES" Func::FormatBytes, 1, 1;
    "FORMAT_PICO_TIME" Func::FormatPicoTime, 1, 1;
    "FROM_BASE64" Func::FromBase64, 1, 1;
    "FROM_DAYS" Func::FromDays, 1, 1;
    "FROM_UNIXTIME" Func::FromUnixtime, 1, 2;
    "GREATEST" Func::Greatest(CompareMode::Int), 2, ANY;
    "HEX" Func::Hex, 1, 1;
    "HOUR" Func::Hour, 1, 1;
    "IF" Func::If, 3, 3;
    "IFNULL" Func::IfNull, 2, 2;
    "INET6_ATON" Func::Inet6Aton, 1, 1;
    "INET6_NTOA" Func::Inet6Ntoa, 1, 1;
    "INET_ATON" Func::InetAton, 1, 1;
    "INET_NTOA" Func::InetNtoa, 1, 1;
    "INSERT" Func::Insert, 4, 4;
    "INSTR" Func::Locate, 2, 2;
    "INTERVAL" Func::Interval, 2, ANY;
    "ISNULL" Func::IsNull, 1, 1;
    "IS_IPV4" Func::IsIpv4, 1, 1;
    "IS_IPV4_COMPAT" Func::IsIpv4Compat, 1, 1;
    "IS_IPV4_MAPPED" Func::IsIpv4Mapped, 1, 1;
    "IS_IPV6" Func::IsIpv6, 1, 1;
    "IS_UUID" Func::IsUuid, 1, 1;
    "JSON_ARRAY" Func::JsonArray, 0, ANY;
    "JSON_ARRAY_APPEND" Func::JsonArrayAppend, 3, ANY;
    "JSON_ARRAY_INSERT" Func::JsonArrayInsert, 3, ANY;
    "JSON_CONTAINS" Func::JsonContains, 2, 3;
    "JSON_CONTAINS_PATH" Func::JsonContainsPath, 3, ANY;
    "JSON_DEPTH" Func::JsonDepth, 1, 1;
    "JSON_EXTRACT" Func::JsonExtract, 2, ANY;
    "JSON_INSERT" Func::JsonInsert, 3, ANY;
    "JSON_KEYS" Func::JsonKeys, 1, 2;
    "JSON_LENGTH" Func::JsonLength, 1, 2;
    "JSON_MERGE" Func::JsonMergePreserve, 2, ANY;
    "JSON_MERGE_PATCH" Func::JsonMergePatch, 2, ANY;
    "JSON_MERGE_PRESERVE" Func::JsonMergePreserve, 2, ANY;
    "JSON_OBJECT" Func::JsonObject, 0, ANY;
    "JSON_OVERLAPS" Func::JsonOverlaps, 2, 2;
    "JSON_PRETTY" Func::JsonPretty, 1, 1;
    "JSON_QUOTE" Func::JsonQuote, 1, 1;
    "JSON_REMOVE" Func::JsonRemove, 2, ANY;
    "JSON_REPLACE" Func::JsonReplace, 3, ANY;
    "JSON_SCHEMA_VALID" Func::JsonSchemaValid, 2, 2;
    "JSON_SCHEMA_VALIDATION_REPORT" Func::JsonSchemaValidationReport, 2, 2;
    "JSON_SEARCH" Func::JsonSearch, 3, ANY;
    "JSON_SET" Func::JsonSet, 3, ANY;
    "JSON_STORAGE_FREE" Func::JsonStorageFree, 1, 1;
    "JSON_STORAGE_SIZE" Func::JsonStorageSize, 1, 1;
    "JSON_TYPE" Func::JsonType, 1, 1;
    "JSON_UNQUOTE" Func::JsonUnquote, 1, 1;
    "JSON_VALID" Func::JsonValid, 1, 1;
    "LAST_DAY" Func::LastDay, 1, 1;
    "LCASE" Func::Lower, 1, 1;
    "LEAST" Func::Least(CompareMode::Int), 2, ANY;
    "LEFT" Func::Left, 2, 2;
    "LENGTH" Func::Length, 1, 1;
    "LN" Func::Ln, 1, 1;
    "LOAD_FILE" Func::LoadFile, 1, 1;
    "LOCATE" Func::Locate, 2, 3;
    "LOG" Func::Log, 1, 2;
    "LOG10" Func::Log10, 1, 1;
    "LOG2" Func::Log2, 1, 1;
    "LOWER" Func::Lower, 1, 1;
    "LPAD" Func::Lpad, 3, 3;
    "LTRIM" Func::TrimLeading, 1, 1;
    "MAKEDATE" Func::MakeDate, 2, 2;
    "MAKETIME" Func::MakeTime, 3, 3;
    "MAKE_SET" Func::MakeSet, 2, ANY;
    "MD5" Func::Md5, 1, 1;
    "MICROSECOND" Func::Microsecond, 1, 1;
    "MID" Func::Substring, 3, 3;
    "MINUTE" Func::Minute, 1, 1;
    "MOD" Func::Mod, 2, 2;
    "MONTH" Func::Month, 1, 1;
    "MONTHNAME" Func::MonthName, 1, 1;
    "NAME_CONST" Func::NameConst, 2, 2;
    "NULLIF" Func::NullIf(CompareMode::Int), 2, 2;
    "OCT" Func::Oct, 1, 1;
    "OCTET_LENGTH" Func::Length, 1, 1;
    "ORD" Func::Ord, 1, 1;
    "PERIOD_ADD" Func::PeriodAdd, 2, 2;
    "PERIOD_DIFF" Func::PeriodDiff, 2, 2;
    "PI" Func::Pi, 0, 0;
    "POW" Func::Pow, 2, 2;
    "POWER" Func::Pow, 2, 2;
    "QUARTER" Func::Quarter, 1, 1;
    "QUOTE" Func::Quote, 1, 1;
    "RADIANS" Func::Radians, 1, 1;
    "RAND" Func::Rand, 0, 1;
    "RANDOM_BYTES" Func::RandomBytes, 1, 1;
    "REGEXP_INSTR" Func::RegexpInstr, 2, 6;
    "REGEXP_LIKE" Func::RegexpLike(false), 2, 3;
    "REGEXP_REPLACE" Func::RegexpReplace, 3, 6;
    "REGEXP_SUBSTR" Func::RegexpSubstr, 2, 5;
    "REPEAT" Func::Repeat, 2, 2;
    "REPLACE" Func::Replace, 3, 3;
    "REVERSE" Func::Reverse, 1, 1;
    "RIGHT" Func::Right, 2, 2;
    "ROUND" Func::Round, 1, 2;
    "RPAD" Func::Rpad, 3, 3;
    "RTRIM" Func::TrimTrailing, 1, 1;
    "SECOND" Func::Second, 1, 1;
    "SEC_TO_TIME" Func::SecToTime, 1, 1;
    "SHA" Func::Sha1, 1, 1;
    "SHA1" Func::Sha1, 1, 1;
    "SHA2" Func::Sha2, 2, 2;
    "SIGN" Func::Sign, 1, 1;
    "SIN" Func::Sin, 1, 1;
    "SLEEP" Func::Sleep, 1, 1;
    "GET_LOCK" Func::NamedLock(super::NamedLockOp::Acquire), 2, 2;
    "RELEASE_LOCK" Func::NamedLock(super::NamedLockOp::Release), 1, 1;
    "IS_FREE_LOCK" Func::NamedLock(super::NamedLockOp::IsFree), 1, 1;
    "IS_USED_LOCK" Func::NamedLock(super::NamedLockOp::IsUsed), 1, 1;
    "RELEASE_ALL_LOCKS" Func::NamedLock(super::NamedLockOp::ReleaseAll), 0, 0;
    "SOUNDEX" Func::Soundex, 1, 1;
    "SPACE" Func::Space, 1, 1;
    "SQRT" Func::Sqrt, 1, 1;
    "STATEMENT_DIGEST" Func::StatementDigest, 1, 1;
    "STATEMENT_DIGEST_TEXT" Func::StatementDigestText, 1, 1;
    "STRCMP" Func::Strcmp(CollationId::CODE_POINT), 2, 2;
    "STR_TO_DATE" Func::StrToDate, 2, 2;
    "SUBSTR" Func::Substring, 2, 3;
    "SUBSTRING" Func::Substring, 2, 3;
    "SUBSTRING_INDEX" Func::SubstringIndex, 3, 3;
    "SUBTIME" Func::AddTime { negative: true }, 2, 2;
    "TAN" Func::Tan, 1, 1;
    "TIME" Func::Time, 1, 1;
    "TIMEDIFF" Func::TimeDiff, 2, 2;
    "TIMESTAMP" Func::Timestamp, 1, 2;
    "TIME_FORMAT" Func::TimeFormat, 2, 2;
    "TIME_TO_SEC" Func::TimeToSec, 1, 1;
    "TO_BASE64" Func::ToBase64, 1, 1;
    "TO_DAYS" Func::ToDays, 1, 1;
    "TO_SECONDS" Func::ToSeconds, 1, 1;
    "TRUNCATE" Func::Truncate, 2, 2;
    "UCASE" Func::Upper, 1, 1;
    "UNCOMPRESS" Func::Uncompress, 1, 1;
    "UNCOMPRESSED_LENGTH" Func::UncompressedLength, 1, 1;
    "UNHEX" Func::Unhex, 1, 1;
    "UNIX_TIMESTAMP" Func::UnixTimestamp, 0, 1;
    "UPDATEXML" Func::UpdateXml, 3, 3;
    "UPPER" Func::Upper, 1, 1;
    "UUID" Func::Uuid, 0, 0;
    "UUID_SHORT" Func::UuidShort, 0, 0;
    "UUID_TO_BIN" Func::UuidToBin, 1, 2;
    "VALIDATE_PASSWORD_STRENGTH" Func::PasswordStrength, 1, 1;
    "WEEK" Func::Week, 1, 2;
    "WEEKDAY" Func::WeekDay, 1, 1;
    "WEEKOFYEAR" Func::WeekOfYear, 1, 1;
    "YEAR" Func::Year, 1, 1;
    "YEARWEEK" Func::YearWeek, 1, 2;
}

/// The function called `name`, in upper case.
pub fn function(name: &str) -> Option<Signature> {
    if let Ok(at) = FUNCTIONS.binary_search_by(|(known, ..)| known.cmp(&name)) {
        let (_, func, min, max) = FUNCTIONS[at];
        return Some(Signature { func, min, max });
    }
    super::geometry::function(name).map(|(geo, min, max)| Signature {
        func: Func::Geo(geo),
        min,
        max,
    })
}

/// The names [`function`] knows, geometry aside.
pub fn function_names() -> impl Iterator<Item = &'static str> {
    FUNCTIONS.iter().map(|(name, ..)| *name)
}

/// The type of a decimal operand: integers keep their digits.
fn exact(ty: &Ty) -> (u32, u8) {
    match ty.class {
        Class::Decimal => (ty.digits(), ty.dec),
        Class::Int | Class::Year | Class::Bit => (ty.digits(), 0),
        Class::Date => (8, 0),
        Class::DateTime => (14 + u32::from(ty.dec), ty.dec),
        Class::Time => (7 + u32::from(ty.dec), ty.dec),
        _ => (10, 0),
    }
}

/// Whether arithmetic on the operand is exact.
fn is_exact_operand(ty: &Ty) -> bool {
    ty.is_exact() || ty.is_temporal() || is_number_literal(ty)
}

/// Hexadecimal and bit literals count as integers beside numbers.
fn is_number_literal(ty: &Ty) -> bool {
    ty.is_binary_text() && ty.coercibility == coercibility::LITERAL
}

fn is_integer_operand(ty: &Ty) -> bool {
    matches!(ty.class, Class::Int | Class::Year | Class::Bit)
        || ty.is_temporal() && ty.dec == 0
        || is_number_literal(ty)
}

fn arithmetic(func: Func, a: &Ty, b: &Ty, no_unsigned_subtraction: bool, increment: u8) -> Ty {
    let unsigned = a.unsigned || b.unsigned || is_number_literal(a) || is_number_literal(b);
    if func == Func::IntDiv {
        return Ty {
            unsigned: a.unsigned || b.unsigned,
            ..Ty::int(a.len.min(21))
        };
    }
    if !(is_exact_operand(a) && is_exact_operand(b)) {
        // NULL takes part as whatever the other side is.
        let null = |ty: &Ty| ty.class == Class::Null;
        if !(null(a) && is_exact_operand(b) || null(b) && is_exact_operand(a)) {
            return Ty::DOUBLE;
        }
    }
    let ((p1, d1), (p2, d2)) = (exact(a), exact(b));
    if func != Func::Div && is_integer_operand(a) && is_integer_operand(b) {
        let unsigned = match func {
            Func::Sub => unsigned && !no_unsigned_subtraction,
            Func::Mod => a.unsigned,
            _ => unsigned,
        };
        let len = match func {
            Func::Mul => a.len.saturating_add(b.len),
            Func::Mod => a.len.max(b.len),
            _ => a.len.max(b.len).saturating_add(1),
        };
        return Ty {
            unsigned,
            ..Ty::int(len.min(21))
        };
    }
    match func {
        Func::Add | Func::Sub => {
            let dec = d1.max(d2);
            let whole = (p1 - u32::from(d1)).max(p2.saturating_sub(u32::from(d2)));
            Ty::decimal(whole + u32::from(dec) + 1, dec)
        }
        Func::Mul => Ty::decimal(p1 + p2, (d1 + d2).min(30)),
        Func::Div => Ty::decimal(
            p1 + u32::from(d2) + u32::from(increment),
            (d1 + increment).min(30),
        ),
        _ => {
            let dec = d1.max(d2);
            Ty::decimal(p1.max(p2), dec)
        }
    }
}

/// The common type of the branches of `IF`, `CASE`, `COALESCE` and the like.
pub fn common_type(types: &[Ty], connection: CollationId, what: &str) -> Result<Ty> {
    let mut known = types.iter().filter(|ty| ty.class != Class::Null);
    let Some(first) = known.next().copied() else {
        return Ok(Ty::binary(0));
    };
    let rest: Vec<Ty> = known.copied().collect();
    let every = |test: &dyn Fn(&Ty) -> bool| test(&first) && rest.iter().all(test);
    let any = |test: &dyn Fn(&Ty) -> bool| test(&first) || rest.iter().any(test);
    let widest = || rest.iter().map(|ty| ty.len).fold(first.len, u32::max);
    if every(&|ty| ty.class == first.class)
        && !matches!(
            first.class,
            Class::Decimal | Class::Str | Class::Enum | Class::Set | Class::Int
        )
    {
        let dec = rest.iter().map(|ty| ty.dec).fold(first.dec, u8::max);
        return Ok(Ty {
            len: widest(),
            dec,
            ..first
        });
    }
    if every(&|ty| matches!(ty.class, Class::Int | Class::Year)) {
        let unsigned = every(&|ty| ty.unsigned);
        // A wide unsigned integer beside a signed one fits neither.
        if !unsigned && any(&|ty| ty.unsigned && ty.len >= 20) {
            return Ok(Ty::decimal(20, 0));
        }
        return Ok(Ty {
            unsigned,
            ..Ty::int(widest())
        });
    }
    if every(&|ty| ty.is_exact()) {
        let dec = rest
            .iter()
            .map(Ty::exact_decimals)
            .fold(first.exact_decimals(), u8::max);
        let whole = std::iter::once(&first)
            .chain(&rest)
            .map(|ty| ty.digits().saturating_sub(u32::from(ty.exact_decimals())))
            .max()
            .unwrap_or(1);
        return Ok(Ty::decimal(whole + u32::from(dec), dec));
    }
    if every(&|ty| ty.is_exact() || matches!(ty.class, Class::Float | Class::Double)) {
        return Ok(Ty::DOUBLE);
    }
    if every(&Ty::is_temporal) {
        let dec = rest.iter().map(|ty| ty.dec).fold(first.dec, u8::max);
        return Ok(Ty::datetime(dec));
    }
    if every(&|ty| ty.class == Class::Json) {
        return Ok(first);
    }
    let all: Vec<Ty> = std::iter::once(first).chain(rest).collect();
    let (collation, coercibility) = aggregate_collation(what, &all, connection, false)?;
    Ok(Ty::text(
        all.iter().map(text_width).max().unwrap_or(0),
        collation,
        coercibility,
    ))
}

/// The widest text a value of the type has.
fn text_width(ty: &Ty) -> u32 {
    match ty.class {
        Class::Float | Class::Double if ty.dec >= NOT_FIXED => 23,
        _ => ty.len,
    }
}

/// What resolving a call reads besides its arguments.
#[derive(Debug, Clone, Copy)]
pub struct Context {
    pub connection: CollationId,
    pub no_unsigned_subtraction: bool,
    pub div_precision_increment: u8,
}

/// The integer a constant argument holds, where a type depends on it.
pub type Constant<'a> = &'a dyn Fn(usize) -> Option<i64>;

/// The type of `func` over arguments of `types`.
#[allow(clippy::too_many_lines)]
pub fn result_type(
    func: Func,
    name: &str,
    types: &[Ty],
    constant: Constant<'_>,
    context: &Context,
) -> Result<Ty> {
    use Func::*;
    let arg = |at: usize| types.get(at).copied().unwrap_or(Ty::NULL);
    let connection = context.connection;
    let fresh = |len: u32| Ty::text(len, connection, coercibility::LITERAL);
    let combined = |types: &[Ty], len: u32| -> Result<Ty> {
        let (collation, coercibility) =
            aggregate_collation(&name.to_ascii_lowercase(), types, connection, false)?;
        Ok(Ty::text(len, collation, coercibility))
    };
    let like = |at: usize, len: u32| combined(&types[at..=at], len);
    let unsigned = |len| Ty {
        unsigned: true,
        ..Ty::int(len)
    };
    Ok(match func {
        Typed | SystemVariable | Cast | ConvertUsing | LocalTime | JsonValue | Geo(_) => Ty::NULL,
        Add | Sub | Mul | Div | IntDiv | Mod => arithmetic(
            func,
            &arg(0),
            &arg(1),
            context.no_unsigned_subtraction,
            context.div_precision_increment,
        ),
        Neg => {
            let ty = arg(0);
            match ty.class {
                Class::Int | Class::Year | Class::Bit => Ty::int(ty.len.saturating_add(1).min(21)),
                _ if is_integer_operand(&ty) => Ty::INT,
                _ if is_exact_operand(&ty) => {
                    let (digits, dec) = exact(&ty);
                    Ty::decimal(digits, dec)
                }
                Class::Null => Ty::INT,
                _ => Ty::DOUBLE,
            }
        }
        BitAnd | BitOr | BitXor | BitNot | ShiftLeft | ShiftRight => {
            let binary = |ty: &Ty| ty.is_binary_text() && ty.coercibility != coercibility::LITERAL;
            let both = matches!(func, BitAnd | BitOr | BitXor);
            let is_binary = if both {
                binary(&arg(0)) && (arg(1).is_binary_text())
                    || binary(&arg(1)) && arg(0).is_binary_text()
            } else {
                binary(&arg(0))
            };
            if is_binary {
                Ty::binary(arg(0).len.max(if both { arg(1).len } else { 0 }))
            } else {
                Ty {
                    len: 21,
                    ..Ty::UINT
                }
            }
        }
        Truth
        | Not
        | Xor
        | Compare(..)
        | NullSafeEqual(_)
        | Between { .. }
        | In { .. }
        | Like { .. }
        | LikeEscape { .. }
        | IsNull
        | RegexpLike(_)
        | JsonValid
        | JsonContains
        | JsonContainsPath
        | JsonOverlaps
        | JsonSchemaValid
        | MemberOf
        | IsUuid
        | IsIpv4
        | IsIpv6
        | IsIpv4Compat
        | IsIpv4Mapped => Ty::BOOL,
        If => common_type(&types[1..], connection, "if")?,
        IfNull | Coalesce => common_type(types, connection, &name.to_ascii_lowercase())?,
        NullIf(_) => match arg(0) {
            ty if ty.class == Class::Null => Ty::binary(0),
            ty => ty,
        },
        Greatest(_) | Least(_) => common_type(types, connection, &name.to_ascii_lowercase())?,
        Interval | Field | FindInSet | Strcmp(_) | Locate | Ascii | Ord | CharLength | Length
        | BitLength | BitCount | Coercibility | RegexpInstr | UncompressedLength
        | PasswordStrength | DateDiff | TimestampDiff(_) | Extract(_) | Month | Day | Hour
        | Minute | Second | Microsecond | Quarter | DayOfWeek | WeekDay | DayOfYear | Week
        | WeekOfYear | YearWeek | ToDays | TimeToSec | PeriodAdd | PeriodDiff | JsonDepth
        | JsonLength | JsonStorageSize | JsonStorageFree | Sleep | Benchmark | NamedLock(_) => {
            Ty::int(match func {
                TimestampDiff(_) | PeriodAdd | PeriodDiff | ToSeconds | Microsecond => 21,
                JsonDepth | JsonLength | JsonStorageSize | JsonStorageFree | RegexpInstr => 21,
                _ => 10,
            })
        }
        ToSeconds | Sign => Ty::INT,
        Year => Ty {
            unsigned: true,
            class: Class::Year,
            ..Ty::int(4)
        },
        Elt => combined(
            &types[1..],
            types[1..].iter().map(text_width).max().unwrap_or(0),
        )?,
        Abs => {
            let ty = arg(0);
            match ty.class {
                Class::Int | Class::Year | Class::Bit | Class::Decimal => ty,
                _ if is_exact_operand(&ty) => {
                    let (digits, dec) = exact(&ty);
                    Ty::decimal(digits, dec)
                }
                Class::Null => Ty::DOUBLE,
                _ => Ty::DOUBLE,
            }
        }
        Ceil | Floor => {
            let ty = arg(0);
            match ty.class {
                Class::Int | Class::Year | Class::Bit => ty,
                Class::Decimal => {
                    let whole = ty.digits() - u32::from(ty.dec);
                    Ty::decimal(whole + 1, 0)
                }
                _ if ty.is_temporal() => Ty::INT,
                _ => Ty {
                    dec: 0,
                    ..Ty::DOUBLE
                },
            }
        }
        Round | Truncate => {
            let ty = arg(0);
            let places = if types.len() > 1 {
                constant(1)
            } else {
                Some(0)
            };
            match ty.class {
                Class::Int | Class::Year | Class::Bit => Ty {
                    class: Class::Int,
                    ..ty
                },
                _ if is_exact_operand(&ty) => {
                    let (digits, dec) = exact(&ty);
                    let whole = digits - u32::from(dec);
                    match places {
                        Some(places) => {
                            let kept = places.clamp(0, i64::from(dec)) as u8;
                            let carry = u32::from(func == Round && kept < dec);
                            Ty::decimal(whole + carry + u32::from(kept), kept)
                        }
                        None => Ty::decimal(digits, dec),
                    }
                }
                _ => Ty::DOUBLE,
            }
        }
        Sqrt | Pow | Exp | Ln | Log | Log2 | Log10 | Sin | Cos | Tan | Cot | Asin | Acos | Atan
        | Degrees | Radians | Rand => Ty::DOUBLE,
        Pi => Ty {
            dec: 6,
            len: 8,
            ..Ty::DOUBLE
        },
        Crc32 => unsigned(10),
        InetAton => unsigned(21),
        UuidShort => unsigned(21),
        Conv | Bin | Oct => fresh(65),
        Format => fresh(arg(0).len.saturating_add(arg(0).len / 3 + 2 + 30)),
        FormatBytes | FormatPicoTime => fresh(11),
        CharFn => Ty::binary(types.len() as u32 * 4),
        Concat => combined(
            types,
            types
                .iter()
                .map(text_width)
                .fold(0, |sum: u32, len| sum.saturating_add(len)),
        )?,
        ConcatWs => {
            let separators = arg(0)
                .len
                .saturating_mul(types.len().saturating_sub(2) as u32);
            combined(
                types,
                types[1..]
                    .iter()
                    .map(text_width)
                    .fold(separators, u32::saturating_add),
            )?
        }
        Upper | Lower | Reverse | Trim | TrimLeading | TrimTrailing | Soundex => {
            let with = if func == Trim { types } else { &types[..1] };
            let len = arg(0).len;
            combined(with, if func == Soundex { len.max(4) } else { len })?
        }
        Left | Right => like(
            0,
            constant(1).map_or(arg(0).len, |n| arg(0).len.min(n.max(0) as u32)),
        )?,
        Substring => {
            let mut len = arg(0).len;
            if let Some(count) = constant(2) {
                len = len.min(count.max(0) as u32);
            }
            like(0, len)?
        }
        SubstringIndex => combined(&types[..2], arg(0).len)?,
        Lpad | Rpad => {
            if arg(0).class == Class::Null {
                // MySQL resolves the padding of a bare NULL to binary.
                Ty::binary(u32::MAX)
            } else {
                combined(
                    &[arg(0), arg(2)],
                    constant(1).map_or(u32::MAX, |n| n.clamp(0, i64::from(u32::MAX)) as u32),
                )?
            }
        }
        Repeat => like(
            0,
            constant(1).map_or(u32::MAX, |n| {
                arg(0)
                    .len
                    .saturating_mul(n.clamp(0, i64::from(u32::MAX)) as u32)
            }),
        )?,
        Space => fresh(constant(0).map_or(u32::MAX, |n| n.clamp(0, i64::from(u32::MAX)) as u32)),
        Replace => {
            let grown = if arg(1).len == 0 {
                arg(0).len
            } else {
                (arg(0).len / arg(1).len.max(1)).saturating_mul(arg(2).len.max(arg(1).len))
            };
            combined(types, arg(0).len.max(grown))?
        }
        Insert => combined(&[arg(0), arg(3)], arg(0).len.saturating_add(arg(3).len))?,
        Hex => fresh(
            arg(0)
                .len
                .saturating_mul(2)
                .saturating_mul(if arg(0).is_textual() {
                    u32::from(arg(0).charset().max_bytes())
                } else {
                    1
                })
                .max(16),
        ),
        Unhex | FromBase64 | Uncompress | Compress | WeightString | AesEncrypt | AesDecrypt
        | RandomBytes | LoadFile => {
            let len = arg(0).len;
            Ty::binary(match func {
                Unhex => len.saturating_mul(u32::from(arg(0).charset().max_bytes())) / 2,
                AesEncrypt => len.saturating_add(16) / 16 * 16,
                RandomBytes => 1024,
                _ => len.saturating_mul(4),
            })
        }
        Quote => like(0, arg(0).len.saturating_mul(2).saturating_add(2))?,
        ExportSet => fresh(
            arg(1)
                .len
                .max(arg(2).len)
                .saturating_mul(64)
                .saturating_add(63),
        ),
        MakeSet => combined(
            &types[1..],
            types[1..]
                .iter()
                .map(text_width)
                .fold(types.len() as u32 - 2, u32::saturating_add),
        )?,
        ToBase64 => fresh(arg(0).len.saturating_mul(4) / 3 + 4),
        Charset | Collation => Ty::text(64, CollationId::UTF8MB3_GENERAL_CI, coercibility::LITERAL),
        RegexpReplace | RegexpSubstr => {
            let first = arg(0);
            if first.is_binary_text() || arg(1).is_binary_text() {
                return Err(error(
                    3995,
                    format!(
                        "Character set '{}' cannot be used in conjunction with '{}' in call to {}.",
                        arg(1).collation.name(),
                        first.collation.name(),
                        name.to_ascii_lowercase()
                    ),
                ));
            }
            let len = if func == RegexpSubstr {
                first.len
            } else {
                u32::MAX
            };
            combined(&types[..2], len)?
        }
        Md5 => fresh(32),
        Sha1 => fresh(40),
        Sha2 => fresh(match constant(1) {
            Some(224) => 56,
            Some(384) => 96,
            Some(512) => 128,
            _ => 64,
        }),
        StatementDigest => fresh(64),
        StatementDigestText => fresh(u32::MAX),
        Uuid => Ty::text(36, CollationId::UTF8MB3_GENERAL_CI, coercibility::LITERAL),
        BinToUuid => fresh(36),
        UuidToBin | Inet6Aton => Ty::binary(16),
        Inet6Ntoa => fresh(39),
        InetNtoa => fresh(15),
        Now | UtcNow | SysDate => Ty::datetime(decimals_argument(constant(0))),
        CurTime | UtcTime => Ty::time(decimals_argument(constant(0))),
        CurDate | UtcDate | Date | LastDay | FromDays | MakeDate => Ty::DATE,
        DateAdd { unit, .. } => {
            let ty = arg(0);
            let dec = if unit.has_micros() {
                6
            } else if unit == Unit::Second {
                ty_fraction(&arg(1))
            } else {
                0
            };
            match ty.class {
                Class::Date if unit.is_date_unit() => Ty::DATE,
                Class::Date => Ty::datetime(dec),
                Class::DateTime => Ty::datetime(ty.dec.max(dec)),
                Class::Time if !unit.is_date_unit() => Ty::time(ty.dec.max(dec)),
                Class::Time => Ty::datetime(ty.dec.max(dec)),
                _ => fresh(29),
            }
        }
        Time => Ty::time(ty_fraction(&arg(0))),
        Timestamp => Ty::datetime(types.iter().map(ty_fraction).max().unwrap_or(0)),
        MakeTime => Ty::time(ty_fraction(&arg(2))),
        SecToTime => Ty::time(ty_fraction(&arg(0))),
        AddTime { .. } => match arg(0).class {
            Class::Time => Ty::time(arg(0).dec.max(ty_fraction(&arg(1)))),
            Class::Date | Class::DateTime => Ty::datetime(arg(0).dec.max(ty_fraction(&arg(1)))),
            _ => fresh(29),
        },
        TimeDiff => Ty::time(ty_fraction(&arg(0)).max(ty_fraction(&arg(1)))),
        UnixTimestamp => {
            let dec = if types.is_empty() {
                0
            } else {
                ty_fraction(&arg(0))
            };
            if dec == 0 {
                Ty::INT
            } else {
                Ty::decimal(11 + u32::from(dec), dec)
            }
        }
        FromUnixtime if types.len() > 1 => fresh(format_width(constant_len(&arg(1)))),
        FromUnixtime => Ty::datetime(ty_fraction(&arg(0))),
        ConvertTz => Ty::datetime(ty_fraction(&arg(0))),
        DateFormat | TimeFormat => fresh(format_width(constant_len(&arg(1)))),
        StrToDate => Ty::datetime(6),
        GetFormat => fresh(17),
        DayName | MonthName => fresh(9),
        JsonArray
        | JsonObject
        | JsonExtract
        | JsonKeys
        | JsonSearch
        | JsonSet
        | JsonInsert
        | JsonReplace
        | JsonRemove
        | JsonArrayAppend
        | JsonArrayInsert
        | JsonMergePreserve
        | JsonMergePatch
        | JsonSchemaValidationReport
        | CastJson
        | JsonItem => Ty::JSON,
        JsonQuote | JsonUnquote | JsonPretty => Ty::text(
            u32::MAX,
            CharsetId::UTF8MB4
                .default_collation()
                .max(CollationId::UTF8MB4_BIN),
            coercibility::IMPLICIT,
        ),
        JsonType => Ty::text(17, CollationId::UTF8MB4_0900_AI_CI, coercibility::LITERAL),
        AnyValue | SetInsertId => arg(0),
        AssignVariable => arg(1),
        Variable => Ty::NULL,
        RowKey => Ty::binary(u32::MAX),
        NameConst => arg(1),
        Match { .. } => Ty::DOUBLE,
        ExtractValue | UpdateXml => fresh(u32::MAX),
    })
}

fn decimals_argument(constant: Option<i64>) -> u8 {
    constant.unwrap_or(0).clamp(0, 6) as u8
}

fn constant_len(ty: &Ty) -> u32 {
    ty.len
}

/// A format of `len` characters gives at most ten for each two.
fn format_width(len: u32) -> u32 {
    len.saturating_mul(10)
}

/// Decimals of seconds an argument can carry.
fn ty_fraction(ty: &Ty) -> u8 {
    match ty.class {
        Class::Decimal | Class::DateTime | Class::Time => ty.dec.min(6),
        Class::Int | Class::Year | Class::Bit | Class::Date | Class::Null => 0,
        _ => 6,
    }
}

/// The type of `CONCAT` over arguments of `types`.
pub fn concat_type(types: &[Ty], connection: CollationId) -> Result<Ty> {
    let context = Context {
        connection,
        no_unsigned_subtraction: false,
        div_precision_increment: 4,
    };
    result_type(Func::Concat, "group_concat", types, &|_| None, &context)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTEXT: Context = Context {
        connection: CollationId::UTF8MB4_0900_AI_CI,
        no_unsigned_subtraction: false,
        div_precision_increment: 4,
    };

    #[test]
    fn names_are_sorted_for_the_search() {
        for pair in FUNCTIONS.windows(2) {
            assert!(pair[0].0 < pair[1].0, "{} {}", pair[0].0, pair[1].0);
        }
        assert_eq!(function("CONCAT").unwrap().func, Func::Concat);
        assert!(function("NVL").is_none());
    }

    #[test]
    fn decimal_results_have_the_digits_the_server_declares() {
        let of = |func, a, b| {
            let ty = result_type(func, "", &[a, b], &|_| None, &CONTEXT).unwrap();
            (ty.class, ty.digits(), ty.dec)
        };
        let d = Ty::decimal(10, 2);
        let int = Ty::int(11);
        let one = Ty::int(2);
        assert_eq!(of(Func::Add, d, one), (Class::Decimal, 11, 2));
        assert_eq!(of(Func::Mul, d, d), (Class::Decimal, 20, 4));
        assert_eq!(of(Func::Div, int, one), (Class::Decimal, 14, 4));
        assert_eq!(of(Func::Div, d, one), (Class::Decimal, 14, 6));
        assert_eq!(of(Func::Mod, d, one), (Class::Decimal, 10, 2));
        assert_eq!(of(Func::Add, int, one).0, Class::Int);
        assert_eq!(of(Func::Add, Ty::DOUBLE, one).0, Class::Double);
    }

    #[test]
    fn branches_meet_in_a_common_type() {
        let common = |types: &[Ty]| {
            common_type(types, CollationId::UTF8MB4_0900_AI_CI, "case")
                .unwrap()
                .class
        };
        assert_eq!(common(&[Ty::int(11), Ty::decimal(10, 2)]), Class::Decimal);
        assert_eq!(common(&[Ty::DATE, Ty::datetime(0)]), Class::DateTime);
        assert_eq!(common(&[Ty::DATE, Ty::time(0)]), Class::DateTime);
        assert_eq!(common(&[Ty::int(11), Ty::DATE]), Class::Str);
        assert_eq!(common(&[Ty::NULL, Ty::int(1)]), Class::Int);
        assert_eq!(common(&[Ty::NULL, Ty::NULL]), Class::Str);
    }
}

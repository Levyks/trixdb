//! Dialect spelling and arity registry for built-in scalar functions.

use trixdb_core::Dialect;
use trixdb_ir::expr::{
    ConcatMode, ExtremumNullMode, JsonFunc, ModZeroMode, MySqlFunc, OracleFunc, ReplaceMode,
    ScalarFunc, SqrtNegativeMode, TrimSide,
};

/// A typed builtin primitive with its arity contract, resolved once per
/// dialect through the registry below (D3.3). Dialects never share a flat
/// namespace: Oracle spellings are unreachable in MySQL sessions and vice
/// versa, so a wrong-dialect function fails at bind time rather than
/// silently executing with the wrong semantics.
#[derive(Debug, Clone, Copy)]
pub(super) struct BuiltinDef {
    pub(super) min_args: usize,
    pub(super) max_args: usize,
    pub(super) kind: BuiltinKind,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum BuiltinKind {
    /// An ordinary row-evaluated scalar primitive.
    Scalar(ScalarFunc),
    /// A statement-clock reading substituted as a literal at bind time.
    StatementTimestamp,
    /// Oracle `NVL2(expr, if_not_null, if_null)` desugared to `CASE`.
    Nvl2,
    /// MySQL `IF(cond, then_expr, else_expr)` desugared to `CASE`.
    If,
}

pub(super) fn builtin_def(dialect: Dialect, name: &str) -> Option<BuiltinDef> {
    const fn scalar(func: ScalarFunc, min_args: usize, max_args: usize) -> BuiltinDef {
        BuiltinDef {
            min_args,
            max_args,
            kind: BuiltinKind::Scalar(func),
        }
    }
    const fn clock() -> BuiltinDef {
        BuiltinDef {
            min_args: 0,
            max_args: 0,
            kind: BuiltinKind::StatementTimestamp,
        }
    }
    // Functions common to both dialects of the shared embedded subset.
    let common = match name {
        "COALESCE" => Some(scalar(ScalarFunc::Coalesce, 1, usize::MAX)),
        "UPPER" => Some(scalar(ScalarFunc::Upper, 1, 1)),
        "LOWER" => Some(scalar(ScalarFunc::Lower, 1, 1)),
        "LENGTH" => Some(scalar(ScalarFunc::Length, 1, 1)),
        // SUBSTR/SUBSTRING share 1-based positioning with negative counts
        // from the end across both supported dialects.
        "SUBSTR" | "SUBSTRING" => Some(scalar(ScalarFunc::Substr, 2, 3)),
        "TRIM" => Some(scalar(ScalarFunc::Trim(TrimSide::Both), 1, 2)),
        "LTRIM" => Some(scalar(ScalarFunc::Trim(TrimSide::Leading), 1, 2)),
        "RTRIM" => Some(scalar(ScalarFunc::Trim(TrimSide::Trailing), 1, 2)),
        "LPAD" => Some(scalar(ScalarFunc::Lpad, 2, 3)),
        "RPAD" => Some(scalar(ScalarFunc::Rpad, 2, 3)),
        "LEFT" => Some(scalar(ScalarFunc::Left, 2, 2)),
        "RIGHT" => Some(scalar(ScalarFunc::Right, 2, 2)),
        "INITCAP" => Some(scalar(ScalarFunc::Initcap, 1, 1)),
        "ASCII" => Some(scalar(ScalarFunc::Ascii, 1, 1)),
        "REVERSE" => Some(scalar(ScalarFunc::Reverse, 1, 1)),
        "ROUND" => Some(scalar(ScalarFunc::Round, 1, 2)),
        "FLOOR" => Some(scalar(ScalarFunc::Floor, 1, 1)),
        "CEIL" | "CEILING" => Some(scalar(ScalarFunc::Ceil, 1, 1)),
        "ABS" => Some(scalar(ScalarFunc::Abs, 1, 1)),
        "POWER" | "POW" => Some(scalar(ScalarFunc::Power, 2, 2)),
        "SIGN" => Some(scalar(ScalarFunc::Sign, 1, 1)),
        "GREATEST" => Some(scalar(
            ScalarFunc::Greatest(ExtremumNullMode::ReturnNullIfAnyNull),
            1,
            usize::MAX,
        )),
        "LEAST" => Some(scalar(
            ScalarFunc::Least(ExtremumNullMode::ReturnNullIfAnyNull),
            1,
            usize::MAX,
        )),
        "NULLIF" => Some(scalar(ScalarFunc::NullIf, 2, 2)),
        _ => None,
    };
    if common.is_some() {
        return common;
    }
    match dialect {
        Dialect::Oracle => match name {
            "NVL" => Some(scalar(ScalarFunc::Nvl, 2, 2)),
            "NVL2" => Some(BuiltinDef {
                min_args: 3,
                max_args: 3,
                kind: BuiltinKind::Nvl2,
            }),
            // DECODE(expr, search, result, ..., default?) — variadic
            // search-equality switching, an Oracle-only idiom with no
            // MySQL analogue.
            "DECODE" => Some(scalar(ScalarFunc::Decode, 3, usize::MAX)),
            "SYSDATE" | "SYSTIMESTAMP" | "CURRENT_TIMESTAMP" | "CURRENT_DATE"
            | "LOCALTIMESTAMP" => Some(clock()),
            "MONTHS_BETWEEN" => Some(scalar(ScalarFunc::Oracle(OracleFunc::MonthsBetween), 2, 2)),
            "NEXT_DAY" => Some(scalar(ScalarFunc::Oracle(OracleFunc::NextDay), 2, 2)),
            "TRANSLATE" => Some(scalar(ScalarFunc::Oracle(OracleFunc::Translate), 3, 3)),
            "REGEXP_LIKE" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RegexpLike), 2, 3)),
            "REGEXP_REPLACE" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RegexpReplace), 2, 6)),
            "REGEXP_SUBSTR" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RegexpSubstr), 2, 6)),
            "REGEXP_INSTR" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RegexpInstr), 2, 7)),
            "REGEXP_COUNT" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RegexpCount), 2, 4)),
            "BITAND" => Some(scalar(ScalarFunc::Oracle(OracleFunc::BitAnd), 2, 2)),
            "REMAINDER" => Some(scalar(ScalarFunc::Oracle(OracleFunc::Remainder), 2, 2)),
            "ROWID_ENC" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RowidEnc), 1, 64)),
            "ROWID_DEC" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RowidDec), 2, 2)),
            "NANVL" => Some(scalar(ScalarFunc::Oracle(OracleFunc::Nanvl), 2, 2)),
            "LNNVL" => Some(scalar(ScalarFunc::Oracle(OracleFunc::Lnnvl), 1, 1)),
            "HEXTORAW" => Some(scalar(ScalarFunc::Oracle(OracleFunc::HexToRaw), 1, 1)),
            "RAWTOHEX" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RawToHex), 1, 1)),
            "NUMTODSINTERVAL" => Some(scalar(
                ScalarFunc::Oracle(OracleFunc::NumToDsInterval),
                2,
                2,
            )),
            "NUMTOYMINTERVAL" => Some(scalar(
                ScalarFunc::Oracle(OracleFunc::NumToYmInterval),
                2,
                2,
            )),
            "SYS_GUID" => Some(scalar(ScalarFunc::Oracle(OracleFunc::SysGuid), 0, 0)),
            "TO_CLOB" => Some(scalar(ScalarFunc::Oracle(OracleFunc::ToClob), 1, 1)),
            "TO_DATE" => Some(scalar(ScalarFunc::ToDate, 1, 2)),
            "TO_TIMESTAMP" => Some(scalar(ScalarFunc::ToTimestamp, 1, 2)),
            "TO_NUMBER" => Some(scalar(ScalarFunc::ToNumber, 1, 2)),
            "TRUNC" => Some(scalar(ScalarFunc::Trunc, 1, 2)),
            "TO_CHAR" => Some(scalar(ScalarFunc::ToChar, 1, 2)),
            "ADD_MONTHS" => Some(scalar(ScalarFunc::AddMonths, 2, 2)),
            "LAST_DAY" => Some(scalar(ScalarFunc::LastDay { strip_time: false }, 1, 1)),
            "CONCAT" => Some(scalar(
                ScalarFunc::Concat(ConcatMode::OracleNullAsEmpty),
                2,
                2,
            )),
            "REPLACE" => Some(scalar(
                ScalarFunc::Replace(ReplaceMode::OracleNullToEmpty),
                2,
                3,
            )),
            "CHR" => Some(scalar(ScalarFunc::Chr, 1, 1)),
            "INSTR" => Some(scalar(ScalarFunc::Instr, 2, 4)),
            "MOD" => Some(scalar(ScalarFunc::Mod(ModZeroMode::ReturnDividend), 2, 2)),
            "SQRT" => Some(scalar(ScalarFunc::Sqrt(SqrtNegativeMode::Error), 1, 1)),
            _ => None,
        },
        Dialect::MySql => match name {
            // IFNULL is the MySQL spelling of the same two-argument null
            // coalescing primitive; the name maps to one primitive once.
            "IFNULL" => Some(scalar(ScalarFunc::Nvl, 2, 2)),
            "IF" => Some(BuiltinDef {
                min_args: 3,
                max_args: 3,
                kind: BuiltinKind::If,
            }),
            // NOW() is one stable UTC statement instant. Precision arguments
            // are outside the current timestamp domain and rejected through
            // the arity contract below.
            "NOW" => Some(clock()),
            "CONCAT" => Some(scalar(
                ScalarFunc::Concat(ConcatMode::MysqlPropagateNull),
                1,
                usize::MAX,
            )),
            "REPLACE" => Some(scalar(
                ScalarFunc::Replace(ReplaceMode::MysqlPropagateNull),
                3,
                3,
            )),
            "CHAR" => Some(scalar(ScalarFunc::Char, 1, usize::MAX)),
            "INSTR" => Some(scalar(ScalarFunc::Instr, 2, 2)),
            "DATEDIFF" => Some(scalar(ScalarFunc::MySql(MySqlFunc::DateDiff), 2, 2)),
            "DATE_FORMAT" => Some(scalar(ScalarFunc::MySql(MySqlFunc::DateFormat), 2, 2)),
            "STR_TO_DATE" => Some(scalar(ScalarFunc::MySql(MySqlFunc::StrToDate), 2, 2)),
            "FROM_UNIXTIME" => Some(scalar(ScalarFunc::MySql(MySqlFunc::FromUnixtime), 1, 1)),
            "UUID" => Some(scalar(ScalarFunc::MySql(MySqlFunc::Uuid), 0, 0)),
            "UUID_TO_BIN" => Some(scalar(ScalarFunc::MySql(MySqlFunc::UuidToBin), 1, 2)),
            "BIN_TO_UUID" => Some(scalar(ScalarFunc::MySql(MySqlFunc::BinToUuid), 1, 2)),
            "MOD" => Some(scalar(ScalarFunc::Mod(ModZeroMode::ReturnNull), 2, 2)),
            "SQRT" => Some(scalar(ScalarFunc::Sqrt(SqrtNegativeMode::ReturnNull), 1, 1)),
            "UCASE" => Some(scalar(ScalarFunc::Upper, 1, 1)),
            "LCASE" => Some(scalar(ScalarFunc::Lower, 1, 1)),
            name if trixdb_dialect_mysql::functions::lookup_basic(name).is_some() => {
                let (basic, sig) = trixdb_dialect_mysql::functions::lookup_basic(name)?;
                Some(scalar(
                    ScalarFunc::MySql(MySqlFunc::Basic(basic)),
                    sig.min_args,
                    sig.max_args,
                ))
            }
            "LAST_DAY" => Some(scalar(ScalarFunc::LastDay { strip_time: true }, 1, 1)),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::Binder;
    use trixdb_core::{DbError, Row, Value};
    use trixdb_ir::Scope;
    use crate::params::BindLayout;
    use trixdb_core::Dialect;
    use crate::LanguageState;
    use sqlparser::ast::{SelectItem, SetExpr, Statement};
    use sqlparser::dialect::{MySqlDialect, OracleDialect};
    use sqlparser::parser::Parser;

    fn eval_sql(dialect: Dialect, sql: &str) -> Result<Value, DbError> {
        let config = match dialect {
            Dialect::Oracle => LanguageState::oracle(),
            Dialect::MySql => LanguageState::mysql(),
        };
        let stmts = match dialect {
            Dialect::Oracle => Parser::parse_sql(&OracleDialect {}, sql).unwrap(),
            Dialect::MySql => Parser::parse_sql(&MySqlDialect {}, sql).unwrap(),
        };
        let Statement::Query(query) = &stmts[0] else {
            panic!("expected SELECT");
        };
        let SetExpr::Select(select) = query.body.as_ref() else {
            panic!("expected Select");
        };
        let SelectItem::UnnamedExpr(expr) = &select.projection[0] else {
            panic!("expected unnamed expr");
        };
        let layout = BindLayout::default();
        let mut binder = Binder::new(&[], &config, &layout);
        let bound = binder.bind(expr, &Scope::empty_row())?;
        bound.eval(&Row::new(vec![]), None)
    }

    #[test]
    fn trim_ltrim_rtrim_and_strings() {
        for dialect in [Dialect::Oracle, Dialect::MySql] {
            assert_eq!(
                eval_sql(dialect, "SELECT TRIM('  hello  ') FROM dual").unwrap(),
                Value::Varchar("hello".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT TRIM(BOTH 'x' FROM 'xxhelloxx') FROM dual").unwrap(),
                Value::Varchar("hello".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT TRIM(LEADING '0' FROM '00420') FROM dual").unwrap(),
                Value::Varchar("420".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT TRIM(TRAILING '!' FROM '!hi!!') FROM dual").unwrap(),
                Value::Varchar("!hi".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT LTRIM('xxabc', 'x') FROM dual").unwrap(),
                Value::Varchar("abc".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT RTRIM('abcyx', 'xy') FROM dual").unwrap(),
                Value::Varchar("abc".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT LPAD('42', 5, '0') FROM dual").unwrap(),
                Value::Varchar("00042".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT RPAD('hi', 5, '._') FROM dual").unwrap(),
                Value::Varchar("hi._.".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT LEFT('abcdef', 3) FROM dual").unwrap(),
                Value::Varchar("abc".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT RIGHT('abcdef', 2) FROM dual").unwrap(),
                Value::Varchar("ef".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT INITCAP('hELLO wORLD-test') FROM dual").unwrap(),
                Value::Varchar("Hello World-Test".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT ASCII('A') FROM dual").unwrap(),
                Value::Int64(65)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT REVERSE('stressed') FROM dual").unwrap(),
                Value::Varchar("desserts".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT POSITION('lo' IN 'hello') FROM dual").unwrap(),
                Value::Int64(4)
            );
        }

        // Dialect-specific REPLACE empty/NULL & CHR/CHAR & INSTR
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT REPLACE('abc', 'b', '') FROM dual").unwrap(),
            Value::Varchar("ac".into())
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT REPLACE('abc', 'b') FROM dual").unwrap(),
            Value::Varchar("ac".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT REPLACE('abc', 'b', '')").unwrap(),
            Value::Varchar("ac".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT REPLACE('abc', 'b', NULL)").unwrap(),
            Value::Null
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT CHR(65) FROM dual").unwrap(),
            Value::Varchar("A".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT CHAR(72, 105)").unwrap(),
            Value::Varchar("Hi".into())
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT INSTR('CORPORATE FLOOR', 'OR', -3, 2) FROM dual"
            )
            .unwrap(),
            Value::Int64(2)
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT INSTR('foobarbar', 'bar')").unwrap(),
            Value::Int64(4)
        );
    }

    #[test]
    fn math_nulls_and_conditionals() {
        for dialect in [Dialect::Oracle, Dialect::MySql] {
            assert_eq!(
                eval_sql(dialect, "SELECT ROUND(12.345, 2) FROM dual").unwrap(),
                Value::Decimal(Decimal::new(1235, 2))
            );
            assert_eq!(
                eval_sql(dialect, "SELECT ROUND(155, -1) FROM dual").unwrap(),
                Value::Int64(160)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT FLOOR(-2.3) FROM dual").unwrap(),
                Value::Decimal(Decimal::new(-3, 0))
            );
            assert_eq!(
                eval_sql(dialect, "SELECT CEIL(-2.3) FROM dual").unwrap(),
                Value::Decimal(Decimal::new(-2, 0))
            );
            assert_eq!(
                eval_sql(dialect, "SELECT CEILING(2.1) FROM dual").unwrap(),
                Value::Decimal(Decimal::new(3, 0))
            );
            assert_eq!(
                eval_sql(dialect, "SELECT ABS(-42) FROM dual").unwrap(),
                Value::Int64(42)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT MOD(10, 3) FROM dual").unwrap(),
                Value::Int64(1)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT POWER(2, 3) FROM dual").unwrap(),
                Value::Float64(8.0)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT POW(3, 2) FROM dual").unwrap(),
                Value::Float64(9.0)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT SQRT(9) FROM dual").unwrap(),
                Value::Float64(3.0)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT SIGN(-7) FROM dual").unwrap(),
                Value::Int64(-1)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT GREATEST(1, 5, 3) FROM dual").unwrap(),
                Value::Int64(5)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT LEAST(1, NULL, 3) FROM dual").unwrap(),
                Value::Null
            );
            assert_eq!(
                eval_sql(dialect, "SELECT NULLIF(5, 5) FROM dual").unwrap(),
                Value::Null
            );
            assert_eq!(
                eval_sql(dialect, "SELECT NULLIF(5, 6) FROM dual").unwrap(),
                Value::Int64(5)
            );
        }

        // Dialect-specific MOD(x, 0), SQRT(-1), NVL2, IFNULL, IF
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT MOD(10, 0) FROM dual").unwrap(),
            Value::Int64(10)
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT MOD(10, 0)").unwrap(),
            Value::Null
        );
        assert!(eval_sql(Dialect::Oracle, "SELECT SQRT(-1) FROM dual").is_err());
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT SQRT(-1)").unwrap(),
            Value::Null
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT NVL2(1, 'yes', 'no') FROM dual").unwrap(),
            Value::Varchar("yes".into())
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT NVL2(NULL, 'yes', 'no') FROM dual").unwrap(),
            Value::Varchar("no".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT IFNULL(NULL, 9)").unwrap(),
            Value::Int64(9)
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT IF(1 > 0, 'ok', 'bad')").unwrap(),
            Value::Varchar("ok".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT IF(NULL, 'ok', 'bad')").unwrap(),
            Value::Varchar("bad".into())
        );
    }

    #[test]
    fn oracle_conversions_dates_and_arithmetic() {
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT TO_NUMBER('42') FROM dual").unwrap(),
            Value::Int64(42)
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT TO_NUMBER('$1,234.50', '$999,999.99') FROM dual"
            )
            .unwrap(),
            Value::Decimal(Decimal::new(123450, 2))
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT TO_NUMBER('FF', 'XX') FROM dual").unwrap(),
            Value::Int64(255)
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT TO_TIMESTAMP('2024-02-29 12:30:45.123456', 'YYYY-MM-DD HH24:MI:SS.FF6') FROM dual"
            )
            .unwrap(),
            eval_sql(
                Dialect::Oracle,
                "SELECT TIMESTAMP '2024-02-29 12:30:45.123456' FROM dual"
            )
            .unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT ADD_MONTHS(DATE '2024-01-31', 1) FROM dual"
            )
            .unwrap(),
            eval_sql(Dialect::Oracle, "SELECT DATE '2024-02-29' FROM dual").unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT LAST_DAY(TIMESTAMP '2024-02-10 15:30:00') FROM dual"
            )
            .unwrap(),
            eval_sql(
                Dialect::Oracle,
                "SELECT TIMESTAMP '2024-02-29 15:30:00' FROM dual"
            )
            .unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::MySql,
                "SELECT LAST_DAY('2024-02-10 15:30:00')"
            )
            .unwrap(),
            eval_sql(Dialect::MySql, "SELECT DATE '2024-02-29'").unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT EXTRACT(YEAR FROM DATE '2024-07-15') FROM dual"
            )
            .unwrap(),
            Value::Int64(2024)
        );
        assert_eq!(
            eval_sql(
                Dialect::MySql,
                "SELECT EXTRACT(MONTH FROM TIMESTAMP '2024-07-15 10:20:30')"
            )
            .unwrap(),
            Value::Int64(7)
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT DATE '2024-01-01' + 0.5 FROM dual"
            )
            .unwrap(),
            eval_sql(
                Dialect::Oracle,
                "SELECT TIMESTAMP '2024-01-01 12:00:00' FROM dual"
            )
            .unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT DATE '2024-01-05' - DATE '2024-01-01' FROM dual"
            )
            .unwrap(),
            Value::Decimal(Decimal::from(4))
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT TIMESTAMP '2024-01-02 12:00:00' - TIMESTAMP '2024-01-01 00:00:00' FROM dual"
            )
            .unwrap(),
            Value::IntervalDs(129_600_000_000)
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT CAST(TIMESTAMP '2024-01-02 12:00:00' AS DATE) - DATE '2024-01-01' FROM dual"
            )
            .unwrap(),
            Value::Decimal(Decimal::new(15, 1))
        );
    }
}

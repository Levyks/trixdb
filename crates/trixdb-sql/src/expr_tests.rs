#[cfg(test)]
mod builtin_tests {
    use crate::config::LanguageState;
    use crate::dialect::BindConfigExt as _;
    use sqlparser::ast::{SelectItem, SetExpr, Statement};
    use sqlparser::dialect::{MySqlDialect, OracleDialect};
    use sqlparser::parser::Parser;
    use trixdb_core::Dialect;
    use trixdb_core::{DbError, Decimal, Row, Value};
    use trixdb_frontend_support::bind::BindLayout;
    use trixdb_frontend_support::expr_bind::Binder;
    use trixdb_ir::Scope;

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
        let mut binder = Binder::new(&[], &config, config.frontend(), &layout);
        let bound = binder.bind(expr, &Scope::empty_row())?;
        bound.eval(&Row::new(vec![]))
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
                eval_sql(dialect, "SELECT LPAD('42', 5, '0') FROM dual").unwrap(),
                Value::Varchar("00042".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT RPAD('hi', 5, '._') FROM dual").unwrap(),
                Value::Varchar("hi._.".into())
            );
            assert_eq!(
                eval_sql(Dialect::MySql, "SELECT LEFT('abcdef', 3) FROM dual").unwrap(),
                Value::Varchar("abc".into())
            );
            // Oracle has no such function: ORA-00904.
            assert!(eval_sql(Dialect::Oracle, "SELECT LEFT('abcdef', 3) FROM dual").is_err());
            assert_eq!(
                eval_sql(Dialect::MySql, "SELECT RIGHT('abcdef', 2) FROM dual").unwrap(),
                Value::Varchar("ef".into())
            );
            // Oracle has no such function: ORA-00904.
            assert!(eval_sql(Dialect::Oracle, "SELECT RIGHT('abcdef', 2) FROM dual").is_err());
            assert_eq!(
                eval_sql(
                    Dialect::Oracle,
                    "SELECT INITCAP('hELLO wORLD-test') FROM dual"
                )
                .unwrap(),
                Value::Varchar("Hello World-Test".into())
            );
            // MySQL has no INITCAP builtin.
            assert!(eval_sql(Dialect::MySql, "SELECT INITCAP('hELLO')").is_err());
            assert_eq!(
                eval_sql(dialect, "SELECT ASCII('A') FROM dual").unwrap(),
                Value::Int64(65)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT REVERSE('stressed') FROM dual").unwrap(),
                Value::Varchar("desserts".into())
            );
            assert_eq!(
                eval_sql(Dialect::MySql, "SELECT POSITION('lo' IN 'hello') FROM dual").unwrap(),
                Value::Int64(4)
            );
            assert!(
                eval_sql(
                    Dialect::Oracle,
                    "SELECT POSITION('lo' IN 'hello') FROM dual"
                )
                .is_err()
            );
        }

        // LTRIM/RTRIM take a trim set in Oracle, while MySQL's native forms
        // take no second argument and trim spaces only.
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT LTRIM('xxabc', 'x') FROM dual").unwrap(),
            Value::Varchar("abc".into())
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT RTRIM('abcyx', 'xy') FROM dual").unwrap(),
            Value::Varchar("abc".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT LTRIM('  abc')").unwrap(),
            Value::Varchar("abc".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT RTRIM('abc  ')").unwrap(),
            Value::Varchar("abc".into())
        );
        assert!(eval_sql(Dialect::MySql, "SELECT LTRIM('xxabc', 'x')").is_err());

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
        // MySQL CHAR() returns a binary string.
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT CHAR(72, 105)").unwrap(),
            Value::Bytes(vec![72, 105])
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
                eval_sql(Dialect::MySql, "SELECT CEILING(2.1) FROM dual").unwrap(),
                Value::Decimal(Decimal::new(3, 0))
            );
            // Oracle has no such function: ORA-00904.
            assert!(eval_sql(Dialect::Oracle, "SELECT CEILING(2.1) FROM dual").is_err());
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
                match dialect {
                    // An exact NUMBER.
                    Dialect::Oracle => Value::Int64(8),
                    Dialect::MySql => Value::Float64(8.0),
                }
            );
            assert_eq!(
                eval_sql(Dialect::MySql, "SELECT POW(3, 2) FROM dual").unwrap(),
                Value::Float64(9.0)
            );
            // Oracle has no such function: ORA-00904.
            assert!(eval_sql(Dialect::Oracle, "SELECT POW(3, 2) FROM dual").is_err());
            assert_eq!(
                eval_sql(dialect, "SELECT SQRT(9) FROM dual").unwrap(),
                match dialect {
                    Dialect::Oracle => Value::Int64(3),
                    Dialect::MySql => Value::Float64(3.0),
                }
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
            eval_sql(Dialect::MySql, "SELECT LAST_DAY('2024-02-10 15:30:00')").unwrap(),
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
            eval_sql(Dialect::Oracle, "SELECT DATE '2024-01-01' + 0.5 FROM dual").unwrap(),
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

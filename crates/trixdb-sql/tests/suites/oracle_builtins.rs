//! Expressions with the answers Oracle 23 Free (23.26) gave for them, recorded
//! through SQL*Plus with the session settings below. SQL*Plus rounds a number to
//! its column, so a number is compared to the digits that were shown.

use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, Outcome, SessionConfig};

const RECORDED: &str = include_str!("../fixtures/oracle23_builtins.txt");

/// Expressions this engine is known to answer differently, by reason. An entry
/// that starts to match fails the test, so the list says what is open.
const KNOWN: &[(&str, &[&str])] = &[
    (
        "the d and f suffixes of binary literals do not parse",
        &[
            "round(2.5d)",
            "round(3.5d)",
            "round(-2.5d)",
            "ceil(1.1d)",
            "mod(7d,0)",
            "remainder(7d,2)",
            "sign(-0.0d)",
            "abs(-5.5f)",
            "power(2,0.5d)",
            "sqrt(-1d)",
            "0.1d+0.2d",
            "dump(1.5f)",
            "dump(1.5d)",
        ],
    ),
    (
        "timestamps carry microseconds",
        &[
            "to_char(timestamp '2024-02-29 13:14:15.123456789','HH:MI:SS.FF AM FF3 FF9 SSSSS')",
            "to_char(timestamp '2024-02-29 13:14:15.123456789','HH24MISSXFF')",
            "to_timestamp('2024-02-29 10:11:12.1234567891','YYYY-MM-DD HH24:MI:SS.FF')",
            "cast(timestamp '2024-02-29 10:00:00.123456789' as timestamp(3))",
        ],
    ),
    (
        "a zoned value keeps its offset, not its region",
        &[
            "to_char(timestamp '2024-07-01 13:14:15 Europe/Paris','TZH:TZM TZR TZD')",
            "to_char(timestamp '2024-02-29 13:14:15 US/Eastern','TZH:TZM TZR TZD')",
            "extract(timezone_region from timestamp '2024-02-29 10:11:12.5 Europe/Paris')",
            "extract(timezone_abbr from timestamp '2024-02-29 10:11:12.5 Europe/Paris')",
        ],
    ),
    (
        "DEFAULT ... ON CONVERSION ERROR and VALIDATE_CONVERSION are missing",
        &[
            "to_number('abc' default 5 on conversion error)",
            "to_date('abc' default '2024-01-01 00:00:00' on conversion error)",
            "cast('abc' as number default 7 on conversion error)",
            "cast('abc' as date default null on conversion error)",
            "validate_conversion('1' as number)",
            "validate_conversion('x' as number)",
        ],
    ),
    (
        "ORA_HASH is missing",
        &[
            "ora_hash('abc')",
            "ora_hash('abc',9)",
            "ora_hash(1)",
            "ora_hash('a',4294967295,1)",
        ],
    ),
    (
        "the function or form is missing",
        &[
            "nls_upper('große','NLS_SORT=XGerman')",
            "nls_initcap('ijsland','NLS_SORT=XDutch')",
            "nls_lower('ABC')",
            "translate('abc' using nchar_cs)",
            "chr(8364 using nchar_cs)",
            "compose('e'||unistr('\\0301'))",
            "decompose('é')",
            "convert('é','US7ASCII')",
            "convert('é','WE8ISO8859P1')",
            "rawtonhex(hextoraw('0a'))",
            "nlssort('abc')",
            "nlssort('Abc','NLS_SORT=BINARY_CI')",
            "nlssort('Ábc','NLS_SORT=BINARY_AI')",
            "length(empty_clob())",
            "empty_clob()",
        ],
    ),
    (
        "DUMP shows the stored form of a datetime, national or interval literal",
        &[
            "dump(date '2024-02-29')",
            "dump(timestamp '2024-02-29 10:11:12.5')",
            "dump(n'ab')",
            "dump(interval '1' day)",
        ],
    ),
    (
        "SQL*Plus shows no control characters",
        &["chr(0)", "chr(256)"],
    ),
    (
        "LIKEB, LIKEC and the escape errors are missing",
        &[
            "case when 'ab' like 'a\\b' escape '\\' then 1 else 0 end",
            "case when 'ab' like 'ab' escape 'xx' then 1 else 0 end",
            "case when 'é' likeb '__' then 1 else 0 end",
            "case when 'abc' likec 'a%' then 1 else 0 end",
            "regexp_like('a')",
        ],
    ),
    (
        "UPPER follows Unicode for the sharp s",
        &["upper('straße')"],
    ),
    (
        "not implemented yet",
        &[
            "to_date('9999-12-31','YYYY-MM-DD')+1",
            "timestamp '2024-02-29 10:00:00 +03:00' at local",
            "'['||to_char(5,'')||']'",
            "'['||to_char(1.5d,'9.99')||']'",
            "sign(binary_double_nan)",
            "5 mod 3",
            "trim(both from '  ab ')||'|'",
            "concat('a','b','c')",
            "nosuchfn(1)",
            "substr('abc')",
        ],
    ),
];

fn shown(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Varchar(text) => text.clone(),
        Value::Bytes(bytes) => bytes.iter().map(|b| format!("{b:02X}")).collect(),
        Value::Bool(value) => value.to_string().to_uppercase(),
        other => trixdb_ir::value::value_to_display_string(other),
    }
}

/// Half a unit in the last digit `text` shows.
fn shown_precision(text: &str, value: f64) -> f64 {
    let mantissa = text.split(['E', 'e']).next().unwrap_or(text);
    let digits = mantissa
        .trim_start_matches(['-', '.', '0'])
        .bytes()
        .filter(u8::is_ascii_digit)
        .count();
    let leading = value.abs().log10().floor();
    0.5001 * 10f64.powf(leading - (digits as f64 - 1.0))
}

fn same(expected: &str, value: &Value) -> bool {
    let got = shown(value);
    // SQL*Plus drops the blanks at the end of a line and, with them, text
    // that is nothing but blanks.
    if got.trim() == expected.trim() {
        return true;
    }
    let special = |text: &str| match text {
        "Inf" => Some(f64::INFINITY),
        "-Inf" => Some(f64::NEG_INFINITY),
        "Nan" => Some(f64::NAN),
        text => text.parse::<f64>().ok(),
    };
    let number = match value {
        Value::Int64(v) => *v as f64,
        Value::Decimal(v) => v.to_f64(),
        Value::Float64(v) => *v,
        _ => return false,
    };
    let text = expected.trim();
    special(text).is_some_and(|expected| {
        expected == number
            || expected.is_nan() && number.is_nan()
            || (expected - number).abs() <= shown_precision(text, expected)
    })
}

#[test]
fn builtins_answer_as_the_reference_did() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for setting in [
        "NLS_DATE_FORMAT = 'YYYY-MM-DD HH24:MI:SS'",
        "NLS_TIMESTAMP_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF'",
        "NLS_TIMESTAMP_TZ_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF TZH:TZM'",
        "TIME_ZONE = '+00:00'",
    ] {
        let sql = format!("ALTER SESSION SET {setting}");
        session.execute(&sql, &[]).unwrap();
    }
    let mut wrong = Vec::new();
    let mut compared = 0;
    for line in RECORDED.lines() {
        let Some((expression, expected)) = line.split_once(" ==> ") else {
            continue;
        };
        let known = KNOWN
            .iter()
            .any(|(_, expressions)| expressions.contains(&expression));
        let before = wrong.len();
        compared += 1;
        // A datetime is shown through the session's format.
        let sql = format!("SELECT {expression} FROM DUAL");
        let result = session
            .execute(&sql, &[])
            .and_then(|execution| match execution.outcome {
                Outcome::Rows(rows) => rows.into_rows(),
                other => panic!("{expression}: {other:?}"),
            });
        let wanted_code: Option<u32> = expected.strip_prefix("ORA-").and_then(|c| c.parse().ok());
        match (result, wanted_code) {
            (Err(error), Some(code)) if trixdb_sql::oracle::code(&error) == code => {}
            (Err(error), _) => wrong.push(format!(
                "{expression}\n    want {expected}\n    got  ORA-{:05} {error}",
                trixdb_sql::oracle::code(&error)
            )),
            (Ok(rows), _) => {
                let value = &rows[0].values[0];
                let matches = wanted_code.is_none()
                    && (same(expected, value)
                        || matches!(
                            value,
                            Value::Timestamp(_)
                                | Value::TimestampTz { .. }
                                | Value::IntervalDs(_)
                                | Value::IntervalYm(_)
                        ) && {
                            let sql = format!("SELECT TO_CHAR({expression}) FROM DUAL");
                            match session.execute(&sql, &[]).map(|e| e.outcome) {
                                Ok(Outcome::Rows(rows)) => rows
                                    .into_rows()
                                    .is_ok_and(|rows| same(expected, &rows[0].values[0])),
                                _ => false,
                            }
                        });
                if !matches {
                    wrong.push(format!(
                        "{expression}\n    want {expected}\n    got  {value:?}"
                    ));
                }
            }
        }
        if known {
            if wrong.len() > before {
                wrong.truncate(before);
            } else {
                wrong.push(format!(
                    "{expression}\n    matches now; take it off the list"
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {compared} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

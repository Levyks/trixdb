//! What a statement means does not depend on how its text is laid out, and the
//! grammar of both dialects reads each construct the way its vendor does.
//!
//! The expectations are written from the vendor manuals. The layout tests need
//! none: every gap between two tokens of a statement takes a comment holding
//! quotes, parentheses and keywords, and the statement must still do the same.

#[allow(unused_imports)]
use crate::support;

use trixdb_core::Value;
use trixdb_engine::result::Outcome;
use trixdb_sql::{Engine, EngineExt as _, EngineOptions, SessionConfig};

/// Comments that mislead a scanner which does not know it is inside one.
const ORACLE_GAPS: &[&str] = &[
    " /* don't ( \" ) KEEP FOR UPDATE WAIT 9 */ ",
    "\n-- it's ) \" ( PARTITION BY returning into\n\t",
    "/**/",
];
const MYSQL_GAPS: &[&str] = &[
    " /* don't ( \" ` ) PARTITION BY */ ",
    "\n-- it's ) \" ` (\n\t",
    "\n# it's ) \" ` (\n",
    "/**/",
];

fn text(value: &Value) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::Int64(value) => value.to_string(),
        Value::Decimal(value) => value.to_string(),
        Value::Bool(value) => i32::from(*value).to_string(),
        Value::Varchar(value) => value.to_string(),
        other => format!("{other:?}"),
    }
}

/// The script's last result, `|` between columns and `/` between rows.
fn run(config: SessionConfig, script: &[&str]) -> Result<String, String> {
    let engine = Engine::in_memory_with_options(EngineOptions {
        retention_janitor_interval: None,
        ..EngineOptions::default()
    })
    .unwrap();
    let mut session = engine.session(config);
    let mut last = String::new();
    for sql in script {
        let done = session
            .execute(sql, &[])
            .map_err(|error| format!("{error}"))?;
        last = match done.outcome {
            Outcome::Rows(mut rows) => {
                let mut out = Vec::new();
                while let Some(row) = rows.next_row().map_err(|error| error.to_string())? {
                    out.push(row.values.iter().map(text).collect::<Vec<_>>().join("|"));
                }
                out.join("/")
            }
            Outcome::Mutation(done) => format!("{} rows", done.affected),
            _ => "done".into(),
        };
    }
    Ok(last)
}

/// `sql` once per gap and filler, one gap replaced at a time. A gap is a space
/// outside quotes: the scripts below put one between any two tokens.
fn relaid(sql: &str, fillers: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut quote = None;
    for (at, c) in sql.char_indices() {
        match (quote, c) {
            (Some(open), _) if open == c => quote = None,
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, ' ') => {
                for filler in fillers {
                    out.push(format!("{}{filler}{}", &sql[..at], &sql[at + 1..]));
                }
            }
            _ => {}
        }
    }
    out
}

/// `sql` with the letters outside quotes in the other case.
fn recased(sql: &str) -> String {
    let mut quote = None;
    sql.chars()
        .map(|c| match quote {
            Some(open) => {
                if open == c {
                    quote = None;
                }
                c
            }
            None => {
                if matches!(c, '\'' | '"' | '`') {
                    quote = Some(c);
                }
                if c.is_ascii_lowercase() {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                }
            }
        })
        .collect()
}

/// Each script's marked statement (`>` in front) must give `expected` however
/// it is laid out. Every deviation is reported, not only the first.
fn check_layouts(config: fn() -> SessionConfig, fillers: &[&str], cases: &[(&[&str], &str)]) {
    let mut wrong = Vec::new();
    for (script, expected) in cases {
        let marked = script
            .iter()
            .position(|sql| sql.starts_with('>'))
            .expect("a marked statement");
        let sql = &script[marked][1..];
        let mut variants = vec![sql.to_string(), recased(sql)];
        variants.extend(relaid(sql, fillers));
        let total = variants.len();
        let failed: Vec<String> = variants
            .iter()
            .filter_map(|variant| {
                let mut script = script.to_vec();
                script[marked] = variant;
                let got = run(config(), &script);
                (got.as_deref() != Ok(*expected))
                    .then(|| format!("{variant:?}\n    expected {expected:?}, got {got:?}"))
            })
            .collect();
        if let Some(first) = failed.first() {
            wrong.push(format!("{} of {total} layouts: {first}", failed.len()));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

const EMP: &str = "CREATE TABLE emp (id NUMBER PRIMARY KEY, boss NUMBER, dept NUMBER, pay NUMBER, name VARCHAR2(20))";
const EMP_ROWS: &str = "INSERT INTO emp SELECT 1, NULL, 10, 100, 'ann' FROM dual UNION ALL SELECT 2, 1, 10, 80, 'cy' FROM dual UNION ALL SELECT 3, 1, 20, 90, 'bo' FROM dual";

#[test]
fn oracle_statements_mean_the_same_in_any_layout() {
    check_layouts(
        SessionConfig::oracle,
        ORACLE_GAPS,
        &[
            (
                &[
                    ">SELECT JSON_VALUE ( '{\"a\":1}' , '$.a' RETURNING NUMBER NULL ON ERROR ) FROM dual",
                ],
                "1",
            ),
            (
                &[
                    ">SELECT JSON_VALUE ( '{\"a\":\"it''s\"}' , '$.a' DEFAULT 'x' ON ERROR ) FROM dual",
                ],
                "it's",
            ),
            (
                &[">SELECT JSON_QUERY ( '{\"a\":[1,2]}' , '$.a' WITH WRAPPER ) FROM dual"],
                "[[1,2]]",
            ),
            (
                &[">SELECT JSON_OBJECT ( 'a' VALUE 1 , 'b' VALUE NULL ABSENT ON NULL ) FROM dual"],
                "{\"a\":1}",
            ),
            (
                &[
                    EMP,
                    EMP_ROWS,
                    ">SELECT MAX ( name ) KEEP ( DENSE_RANK FIRST ORDER BY pay DESC ) FROM emp",
                ],
                "ann",
            ),
            (
                &[
                    EMP,
                    EMP_ROWS,
                    ">SELECT id FROM emp WHERE id = 2 FOR UPDATE WAIT 5",
                ],
                "2",
            ),
            (
                &[
                    EMP,
                    EMP_ROWS,
                    ">SELECT id FROM emp WHERE id = 2 FOR UPDATE OF pay NOWAIT",
                ],
                "2",
            ),
            (
                &[
                    EMP,
                    EMP_ROWS,
                    ">SELECT id FROM emp ORDER BY id FETCH FIRST 1 + 1 ROWS ONLY",
                ],
                "1/2",
            ),
            (
                &[
                    EMP,
                    EMP_ROWS,
                    ">SELECT id FROM emp ORDER BY id OFFSET 1 ROW FETCH NEXT ROW ONLY",
                ],
                "2",
            ),
            (
                &[
                    EMP,
                    EMP_ROWS,
                    ">SELECT id FROM emp WHERE id = ANY ( 1 , 3 ) ORDER BY id",
                ],
                "1/3",
            ),
            (
                &[
                    EMP,
                    EMP_ROWS,
                    ">SELECT id FROM emp WHERE id > ALL ( 1 , 2 ) ORDER BY id",
                ],
                "3",
            ),
            (
                &[
                    EMP,
                    EMP_ROWS,
                    ">SELECT LEVEL , name FROM emp START WITH boss IS NULL CONNECT BY PRIOR id = boss ORDER SIBLINGS BY name",
                ],
                "1|ann/2|bo/2|cy",
            ),
            (
                &[
                    EMP,
                    EMP_ROWS,
                    ">SELECT name , RANK ( ) OVER ( PARTITION BY dept ORDER BY pay DESC NULLS LAST ) FROM emp WHERE dept = 10 ORDER BY 1",
                ],
                "ann|1/cy|2",
            ),
            (
                &[
                    EMP,
                    EMP_ROWS,
                    ">SELECT LISTAGG ( name , ';' ) WITHIN GROUP ( ORDER BY name ) FROM emp",
                ],
                "ann;bo;cy",
            ),
            (
                &[
                    EMP,
                    EMP_ROWS,
                    ">SELECT a . id FROM emp a , emp b WHERE a . boss = b . id ( + ) AND b . id IS NULL",
                ],
                "1",
            ),
            (
                &[
                    EMP,
                    EMP_ROWS,
                    ">MERGE INTO emp t USING ( SELECT 2 AS id FROM dual ) s ON ( t . id = s . id ) WHEN MATCHED THEN UPDATE SET t . pay = 1 WHERE t . pay > 5",
                    "SELECT pay FROM emp WHERE id = 2",
                ],
                "1",
            ),
            (
                &[
                    EMP,
                    EMP_ROWS,
                    ">UPDATE emp e SET e . pay = ( SELECT 7 FROM dual ) , name = 'z' WHERE id = 1",
                    "SELECT pay, name FROM emp WHERE id = 1",
                ],
                "7|z",
            ),
            (
                &[
                    EMP,
                    ">INSERT ALL INTO emp ( id ) VALUES ( 1 ) INTO emp ( id ) VALUES ( 2 ) SELECT 1 FROM dual",
                    "SELECT COUNT(*) FROM emp",
                ],
                "2",
            ),
            (
                &[
                    "CREATE TABLE p (id NUMBER PRIMARY KEY)",
                    "CREATE TABLE c (id NUMBER REFERENCES p (id))",
                    ">DROP TABLE p CASCADE CONSTRAINTS",
                    "SELECT COUNT(*) FROM c",
                ],
                "0",
            ),
            (
                &[
                    ">CREATE TABLE t ( id NUMBER ( * , 2 ) CONSTRAINT nn NOT NULL ENABLE , CONSTRAINT pk PRIMARY KEY ( id ) ENABLE VALIDATE )",
                    "INSERT INTO t VALUES (1.236)",
                    "SELECT id FROM t",
                ],
                "1.24",
            ),
            (
                &[
                    ">CREATE TABLE t ( id NUMBER ( 5 , -2 ) DEFAULT 1250 NOT NULL , at TIMESTAMP ( 3 ) WITH LOCAL TIME ZONE )",
                    "INSERT INTO t (at) VALUES (NULL)",
                    "SELECT id FROM t",
                ],
                "1300",
            ),
            (
                &[
                    ">CREATE TABLE t ( id NUMBER , a INTERVAL DAY ( 2 ) TO SECOND ( 3 ) , b INTERVAL YEAR TO MONTH )",
                    "INSERT INTO t (id) VALUES (4)",
                    "SELECT id FROM t",
                ],
                "4",
            ),
            (
                &[
                    ">CREATE TABLE t ( id NUMBER GENERATED BY DEFAULT ON NULL AS IDENTITY ( INCREMENT BY 2 START WITH 5 NOCACHE ) , v NUMBER )",
                    "INSERT INTO t (v) VALUES (1)",
                    "SELECT id FROM t",
                ],
                "5",
            ),
            (
                &[
                    ">CREATE TABLE t ( id NUMBER , r VARCHAR2 ( 5 CHAR ) ) PARTITION BY RANGE ( id ) ( PARTITION p1 VALUES LESS THAN ( 10 ) , PARTITION p2 VALUES LESS THAN ( MAXVALUE ) )",
                    "INSERT INTO t VALUES (11, 'x')",
                    "SELECT id FROM t",
                ],
                "11",
            ),
            (
                &[
                    ">CREATE SEQUENCE s START WITH 5 INCREMENT BY 3 NOCACHE NOCYCLE NOMAXVALUE",
                    "SELECT s.NEXTVAL FROM dual",
                    "SELECT s.NEXTVAL FROM dual",
                ],
                "8",
            ),
            (
                &[
                    EMP,
                    ">CREATE INDEX i ON emp ( UPPER ( name ) , pay DESC )",
                    "SELECT COUNT(*) FROM emp",
                ],
                "0",
            ),
            (
                &[
                    EMP,
                    ">ALTER TABLE emp ADD ( extra NUMBER DEFAULT 3 , more DATE )",
                    "INSERT INTO emp (id) VALUES (1)",
                    "SELECT extra FROM emp",
                ],
                "3",
            ),
        ],
    );
}

#[test]
fn mysql_statements_mean_the_same_in_any_layout() {
    const T: &str = "CREATE TABLE t (id INT PRIMARY KEY, n INT, v VARCHAR(20))";
    const ROWS: &str = "INSERT INTO t VALUES (1, 10, 'a'), (2, 20, 'b'), (3, 30, 'c')";
    check_layouts(
        SessionConfig::mysql,
        MYSQL_GAPS,
        &[
            (
                &[
                    T,
                    ROWS,
                    ">SELECT id FROM t WHERE v = 'b' OR NOT id < 3 ORDER BY id LIMIT 1 , 5",
                ],
                "3",
            ),
            (
                &[
                    T,
                    ROWS,
                    ">SELECT id FROM t WHERE id BETWEEN 2 AND 3 && n <> 30",
                ],
                "2",
            ),
            (
                &[
                    T,
                    ROWS,
                    ">SELECT GROUP_CONCAT( DISTINCT v ORDER BY v DESC SEPARATOR ';' ) FROM t",
                ],
                "c;b;a",
            ),
            (
                &[
                    T,
                    ROWS,
                    ">INSERT INTO t ( id , n ) VALUES ( 1 , 5 ) ON DUPLICATE KEY UPDATE n = n + VALUES ( n )",
                    "SELECT n FROM t WHERE id = 1",
                ],
                "15",
            ),
            (
                &[
                    T,
                    ROWS,
                    ">INSERT IGNORE INTO t SET id = 4 , v = 'd'",
                    "SELECT v FROM t WHERE id = 4",
                ],
                "d",
            ),
            (
                &[
                    T,
                    ROWS,
                    ">UPDATE t SET n = 0 WHERE id > 1 ORDER BY id DESC LIMIT 1",
                    "SELECT id FROM t WHERE n = 0",
                ],
                "3",
            ),
            (
                &[
                    T,
                    ROWS,
                    ">DELETE a FROM t a JOIN t b ON a . id = b . id + 1",
                    "SELECT id FROM t",
                ],
                "1",
            ),
            (
                &[T, ROWS, ">SELECT CONVERT ( n , CHAR ) FROM t WHERE id = 1"],
                "10",
            ),
            (
                &[
                    ">SELECT JSON_VALUE ( '{\"a\":\"3\"}' , '$.a' RETURNING SIGNED DEFAULT 1 ON EMPTY )",
                ],
                "3",
            ),
            (&[">SELECT CASE WHEN 1 <=> NULL THEN 'x' ELSE 'y' END"], "y"),
            (
                &[">SELECT DATE_FORMAT ( DATE '2024-01-31' + INTERVAL 1 MONTH , '%Y-%m-%d' )"],
                "2024-02-29",
            ),
            (
                &[
                    ">CREATE TABLE q ( id INT UNSIGNED NOT NULL AUTO_INCREMENT , v VARCHAR ( 9 ) CHARACTER SET utf8mb4 DEFAULT 'it''s' COMMENT 'c' , PRIMARY KEY ( id ) , KEY k ( v ( 3 ) ) ) ENGINE = InnoDB COMMENT = 'a;b'",
                    "INSERT INTO q () VALUES ()",
                    "SELECT id, v FROM q",
                ],
                "1|it's",
            ),
            (
                &[
                    ">CREATE TABLE q ( id INT , n INT ) PARTITION BY RANGE ( id ) ( PARTITION a VALUES LESS THAN ( 5 ) , PARTITION b VALUES LESS THAN MAXVALUE )",
                    "INSERT INTO q VALUES (9, 1)",
                    "SELECT id FROM q",
                ],
                "9",
            ),
            (
                &[
                    T,
                    ROWS,
                    ">ALTER TABLE t ADD COLUMN x INT NOT NULL DEFAULT 4 AFTER id , DROP COLUMN n",
                    "SELECT * FROM t WHERE id = 1",
                ],
                "1|4|a",
            ),
            (
                &[
                    T,
                    ROWS,
                    ">CREATE OR REPLACE VIEW w AS SELECT id FROM t WHERE id < 3 WITH CASCADED CHECK OPTION",
                    "SELECT COUNT(*) FROM w",
                ],
                "2",
            ),
        ],
    );
}

fn check(config: fn() -> SessionConfig, cases: &[(&str, &str)]) {
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(sql, expected)| {
            let got = run(config(), &[sql]);
            (got.as_deref() != Ok(*expected))
                .then(|| format!("{sql:?}\n    expected {expected:?}, got {got:?}"))
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

fn check_refused(config: fn() -> SessionConfig, cases: &[&str]) {
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|sql| {
            run(config(), &[sql])
                .ok()
                .map(|got| format!("{sql:?} gave {got:?}"))
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} accepted:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn oracle_tokens_and_precedence() {
    check(
        SessionConfig::oracle,
        &[
            ("SELECT 1 + 2 * 3 FROM dual", "7"),
            ("SELECT (1 + 2) * 3 FROM dual", "9"),
            ("SELECT 10 - 4 - 3 FROM dual", "3"),
            ("SELECT -2 * -3 FROM dual", "6"),
            ("SELECT 5 - -2 FROM dual", "7"),
            ("SELECT 'a' || 'b' || 1 + 1 FROM dual WHERE 1 = 0", ""),
            ("SELECT 1 || 2 FROM dual", "12"),
            ("SELECT 1 FROM dual WHERE NOT 1 = 2", "1"),
            ("SELECT 1 FROM dual WHERE 1 = 1 OR 1 = 1 AND 1 = 2", "1"),
            ("SELECT 1 FROM dual WHERE NOT 1 = 1 OR 1 = 1", "1"),
            ("SELECT 1 FROM dual WHERE 2 BETWEEN 1 AND 3 AND 1 = 1", "1"),
            ("SELECT 1 FROM dual WHERE 1 != 2 AND 1 <> 2 AND 1 ^= 2", "1"),
            (
                "SELECT 1 FROM dual WHERE 1 + 1 IN (2, 3) AND 4 NOT IN (2, 3)",
                "1",
            ),
            (
                "SELECT 1 FROM dual WHERE 'a_c' LIKE 'a\\_c' ESCAPE '\\'",
                "1",
            ),
            (
                "SELECT 1 FROM dual WHERE NULL IS NULL AND 1 IS NOT NULL",
                "1",
            ),
            ("SELECT q'[it's]' FROM dual", "it's"),
            ("SELECT q'{a}b}' FROM dual", "a}b"),
            ("SELECT q'!x''y!' FROM dual", "x''y"),
            ("SELECT Q'<a>' || nq'(b)' FROM dual", "ab"),
            (
                "SELECT q'[it's]', JSON_VALUE('{\"a\":1}', '$.a' RETURNING NUMBER NULL ON ERROR) FROM dual",
                "it's|1",
            ),
            ("SELECT u'\\00e9' || N'x' FROM dual", "éx"),
            ("SELECT 'it''s' FROM dual", "it's"),
            ("SELECT 'a\\nb' FROM dual", "a\\nb"),
            (
                "SELECT 'a--b' /* c */ || '/*d*/' FROM dual -- e",
                "a--b/*d*/",
            ),
            ("SELECT 1/* a /* b */+1 FROM dual", "2"),
            ("SELECT 1--1\n+2 FROM dual", "3"),
            ("SELECT .5 + 1. + 1e1 + 1.5E-1 FROM dual", "11.65"),
            (
                "SELECT \"Mixed\" FROM (SELECT 1 AS \"Mixed\" FROM dual)",
                "1",
            ),
            ("SELECT x FROM (SELECT 1 \"X\" FROM dual)", "1"),
            (
                "SELECT CASE 2 WHEN 1 THEN 'a' WHEN 2 THEN 'b' END FROM dual",
                "b",
            ),
            (
                "SELECT EXTRACT(YEAR FROM DATE '2024-05-06') FROM dual",
                "2024",
            ),
            (
                "SELECT TRIM(LEADING 'x' FROM 'xxaxx') || TRIM(BOTH FROM ' b ') FROM dual",
                "axxb",
            ),
            (
                "SELECT CAST('12' AS NUMBER(5)) + CAST(1 AS INTEGER) FROM dual",
                "13",
            ),
            (
                "SELECT 1 FROM dual UNION SELECT 2 FROM dual INTERSECT SELECT 2 FROM dual",
                "2",
            ),
            (
                "SELECT 1 FROM dual UNION ALL (SELECT 2 FROM dual MINUS SELECT 2 FROM dual)",
                "1",
            ),
            (
                "WITH a (x) AS (SELECT 1 FROM dual), b AS (SELECT x + 1 y FROM a) SELECT x, y FROM a, b",
                "1|2",
            ),
            (
                "SELECT * FROM (SELECT 1 a, 2 b FROM dual) UNPIVOT (v FOR k IN (a, b)) ORDER BY v",
                "A|1/B|2",
            ),
        ],
    );
}

#[test]
fn oracle_refuses_what_is_not_its_grammar() {
    check_refused(
        SessionConfig::oracle,
        &[
            "WITH w AS (INSERT INTO t VALUES (1) RETURNING a) SELECT * FROM w",
            "SELECT 1 FROM",
            "SELECT FROM dual",
            "SELECT 1, FROM dual",
            "SELECT (1 FROM dual",
            "SELECT 1) FROM dual",
            "SELECT 'a FROM dual",
            "SELECT \"a FROM dual",
            "SELECT 1 FROM dual /* open",
            "SELECT q'[a' FROM dual",
            "SELECT 1 FROM dual WHERE",
            "SELECT 1 FROM dual WHERE 1 = = 1",
            "SELECT 1 FROM dual WHERE 1 == 1",
            "SELECT 1 FROM dual GROUP",
            "SELECT 1 FROM dual ORDER 1",
            "SELECT 1 FROM dual LIMIT",
            "SELECT 1 FROM dual; SELECT 2 FROM dual",
            "SELECT `a` FROM (SELECT 1 a FROM dual)",
            "SELECT CASE WHEN 1 = 1 THEN 2 FROM dual",
            "SELECT 1 FROM dual a b c",
            "SELECT 1 WHERE 1 BETWEEN 2",
            "INSERT dual VALUES (1)",
            "CREATE TABLE t (a NUMBER,)",
            "CREATE TABLE t ()",
            "CREATE TABLE t (a NUMBER",
        ],
    );
}

#[test]
fn mysql_tokens_and_precedence() {
    check(
        SessionConfig::mysql,
        &[
            ("SELECT 1 + 2 * 3", "7"),
            ("SELECT 7 DIV 2 + 7 MOD 4 + 7 % 4", "9"),
            ("SELECT 1 | 2 & 3 << 1 + 1", "1"),
            ("SELECT 2 * 3 ^ 1", "4"),
            ("SELECT -2 ^ 2 = (-2) ^ 2", "1"),
            ("SELECT NOT 1 = 2", "1"),
            ("SELECT ! 1 = 0", "1"),
            ("SELECT 1 OR 1 XOR 1 AND 0", "1"),
            ("SELECT 1 || 0 AND 0", "1"),
            ("SELECT ~0 & 5", "5"),
            ("SELECT 'a' 'b' \"c\"", "abc"),
            ("SELECT 'it\\'s' , 'a\\tb' , '10\\%'", "it's|a\tb|10\\%"),
            ("SELECT \"it's\"", "it's"),
            (
                "SELECT 0x41 + 0 , X'42' + 0 , b'11' + 0 , 0b101 + 0",
                "65|66|3|5",
            ),
            ("SELECT 1--1", "2"),
            ("SELECT 1 -- 1\n+ 1", "2"),
            ("SELECT 1 # x\n+ 1", "2"),
            ("SELECT 1 /*! + 1 */", "2"),
            ("SELECT /*!80000 5 + */ 1", "6"),
            ("SELECT 1 /*!99999 + 1 */", "1"),
            ("SELECT 1 /*!+1*/ + 1", "3"),
            ("SELECT _utf8mb4'x' , N'y'", "x|y"),
            ("SELECT `a b` FROM (SELECT 1 AS `a b`) `t t`", "1"),
            ("SELECT 1 `a``b`", "1"),
            (
                "SELECT 1 IS TRUE , NULL IS NOT TRUE , NULL IS UNKNOWN",
                "1|1|1",
            ),
            (
                "SELECT 'abc' REGEXP '^a' , 'abc' NOT RLIKE '^a' , 'abc' NOT LIKE 'b%'",
                "1|0|1",
            ),
            ("SELECT 2 IN (1, 2) = 1", "1"),
            ("SELECT (1, 2) = (1, 2)", "1"),
            (
                "SELECT IF(1 < 2, 'a', 'b') , LEFT('abc', 2) , REPLACE('aa', 'a', 'b')",
                "a|ab|bb",
            ),
            (
                "SELECT EXTRACT(DAY FROM '2024-05-06') , {d '2024-05-06'} = DATE '2024-05-06'",
                "6|1",
            ),
            (
                "SELECT DATEDIFF('2024-03-01', '2024-02-28') , INTERVAL(3, 1, 2, 5)",
                "2|2",
            ),
            ("SELECT 1 UNION SELECT 2 INTERSECT SELECT 3", "1"),
            ("SELECT 1 UNION ALL SELECT 2 ORDER BY 1 DESC LIMIT 1", "2"),
            ("SELECT 1 FROM DUAL WHERE 'a' = 'A'", "1"),
        ],
    );
}

#[test]
fn mysql_refuses_what_is_not_its_grammar() {
    check_refused(
        SessionConfig::mysql,
        &[
            "SELECT",
            "SELECT 1,",
            "SELECT 1 FROM",
            "SELECT (1",
            "SELECT 1)",
            "SELECT 'a",
            "SELECT `a",
            "SELECT 1 /* open",
            "SELECT 1 WHERE 1 = = 1",
            "SELECT 1 LIMIT",
            "SELECT 1; SELECT 2",
            "SELECT q'[a]'",
            "SELECT COUNT (*) FROM (SELECT 1) t",
            "SELECT 1 FROM (SELECT 1)",
            "INSERT INTO t VALUES (1",
            "CREATE TABLE t (a INT,)",
            "CREATE TABLE t (a INT",
            "MERGE INTO t USING s ON (1 = 1) WHEN MATCHED THEN DELETE",
        ],
    );
}

/// A heading is the text of the item as the client wrote it.
#[test]
fn unnamed_items_are_headed_by_their_source() {
    let headings = |config: SessionConfig, sql: &str| {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(config);
        let done = session
            .execute(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
        let (schema, _) = support::rows_and_schema(done);
        schema
            .into_iter()
            .map(|column| column.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        headings(
            SessionConfig::mysql(),
            "SELECT 1+ 1, concat( 'a','b' ), `x` , x X2 FROM (SELECT 1 AS x) t"
        ),
        ["1+ 1", "concat( 'a','b' )", "x", "X2"]
    );
    assert_eq!(
        headings(
            SessionConfig::oracle(),
            "select 1 + 1, upper( 'a' ), dummy, dummy \"d\" from dual"
        ),
        ["1+1", "UPPER('A')", "DUMMY", "d"]
    );
}

/// A bind mark inside a literal, a name or a comment is not a parameter.
#[test]
fn binds_are_read_only_outside_literals_and_comments() {
    let one = |config: SessionConfig, sql: &str, binds: &[Value]| {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(config);
        support::rows(
            session
                .execute(sql, binds)
                .unwrap_or_else(|error| panic!("{sql}: {error}")),
        )
    };
    let int = Value::Int64;
    let word = |text: &str| Value::Varchar(text.into());
    assert_eq!(
        one(
            SessionConfig::oracle(),
            "SELECT ':a' /* :b ? */, :c, q'[:d]', :c \":e\" FROM dual -- :f",
            &[int(1)]
        ),
        [[word(":a"), int(1), word(":d"), int(1)]]
    );
    assert_eq!(
        one(
            SessionConfig::mysql(),
            "SELECT '?' /* ? */, ?, \"?\", ? `?` # ?",
            &[int(1), int(2)]
        ),
        [[word("?"), int(1), word("?"), int(2)]]
    );
}

#[test]
fn oracle_clauses_take_effect() {
    let done: &[(&[&str], &str)] = &[
        (
            &[
                "CREATE TABLE t (a NUMBER, b NUMBER)",
                "INSERT INTO t VALUES (1, 2)",
                "ALTER TABLE t MODIFY (b INVISIBLE)",
                "SELECT * FROM t",
            ],
            "1",
        ),
        (
            &[
                "CREATE TABLE t (a NUMBER, b NUMBER INVISIBLE)",
                "INSERT INTO t (a, b) VALUES (1, 2)",
                "ALTER TABLE t MODIFY b VISIBLE",
                "SELECT * FROM t",
            ],
            "1|2",
        ),
        (
            &[
                "CREATE TABLE t (a NUMBER)",
                "INSERT INTO t VALUES (1)",
                "ALTER TABLE t ADD y NUMBER DEFAULT ON NULL 5",
                "INSERT INTO t (a, y) VALUES (2, NULL)",
                "SELECT a, y FROM t ORDER BY a",
            ],
            "1|5/2|5",
        ),
    ];
    for (script, expected) in done {
        assert_eq!(
            run(SessionConfig::oracle(), script).as_deref(),
            Ok(*expected),
            "{script:?}"
        );
    }
    // A cascade the engine does not run is refused, never narrowed to one table.
    let refused = run(
        SessionConfig::oracle(),
        &[
            "CREATE TABLE p (id NUMBER PRIMARY KEY)",
            "CREATE TABLE c (id NUMBER, p NUMBER REFERENCES p (id) ON DELETE CASCADE)",
            "TRUNCATE TABLE p CASCADE",
        ],
    );
    assert!(refused.is_err(), "{refused:?}");
}

#[test]
fn mysql_table_options_take_effect() {
    let create = "CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a INT) ENGINE = InnoDB \
                  DEFAULT CHARSET = utf8mb4, AUTO_INCREMENT = 7";
    let insert = "INSERT INTO t (a) VALUES (1)";
    let read = "SELECT id FROM t ORDER BY id";
    assert_eq!(
        run(SessionConfig::mysql(), &[create, insert, read]).as_deref(),
        Ok("7")
    );
    let restart = "ALTER TABLE t AUTO_INCREMENT = 50";
    assert_eq!(
        run(
            SessionConfig::mysql(),
            &[create, insert, restart, insert, read]
        )
        .as_deref(),
        Ok("7/50")
    );
}

//! Oracle core SQL metadata, dictionary nullability and typed bind semantics,
//! verified against Oracle 23 Free (23.26.4).

use trixdb_core::{DataType, TextKind, Value};
use trixdb_sql::{BoundParam, Engine, EngineExt as _, Outcome, SessionConfig, StatementRef};

fn session() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    engine.session(SessionConfig::oracle())
}

fn query(s: &mut trixdb_sql::Session, sql: &str) -> Vec<(String, DataType, Vec<Value>)> {
    let cursor = s.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let schema = cursor.schema().to_vec();
    let rows = cursor.into_rows().unwrap();
    let mut out = vec![(String::new(), DataType::Int64, Vec::new()); schema.len()];
    for (i, column) in schema.iter().enumerate() {
        out[i].0 = column.name.clone();
        out[i].1 = column.data_type.clone();
    }
    for row in rows {
        for (i, value) in row.values.into_iter().enumerate() {
            out[i].2.push(value);
        }
    }
    out
}

fn class(dt: &DataType) -> &'static str {
    match dt {
        DataType::Text(text) => match text.kind {
            TextKind::Char => "CHAR",
            TextKind::Nchar => "NCHAR",
            TextKind::Varchar2 => "VARCHAR2",
            TextKind::Nvarchar2 => "NVARCHAR2",
            TextKind::Nclob => "NCLOB",
            TextKind::Long => "LONG",
        },
        DataType::Varchar { .. } => "VARCHAR2",
        DataType::Decimal { .. } => "NUMBER",
        _ => "OTHER",
    }
}

#[test]
fn oracle_expression_descriptors_keep_char_fixed_length_rules() {
    let mut s = session();
    let cols = query(
        &mut s,
        "SELECT 'abc', UPPER('abc'), LOWER('abc'), REVERSE('abc'), CONCAT('a','b'), 'a'||'b', SUBSTR('abc',1,2), TRIM(' a '), NVL(NULL,'x'), COALESCE(NULL,'x'), CASE WHEN 1=1 THEN 'a' ELSE 'b' END, CAST('abc' AS VARCHAR2(5)), TO_CHAR(123), N'abc', q'[abc]' FROM DUAL",
    );
    let classes: Vec<&str> = cols.iter().map(|(_, dt, _)| class(dt)).collect();
    // Literals, case mapping and concatenation of fixed text stay CHAR, and
    // so do COALESCE and CASE over fixed text of one length.
    assert_eq!(
        classes,
        vec![
            "CHAR", "CHAR", "CHAR", "CHAR", "CHAR", "CHAR", "VARCHAR2", "VARCHAR2", "VARCHAR2",
            "CHAR", "CHAR", "VARCHAR2", "VARCHAR2", "NCHAR", "CHAR"
        ]
    );
    // Alternatives of different lengths describe as VARCHAR2 (Oracle 11g and
    // 23 alike), as does NVL2 over text.
    let mixed = query(
        &mut s,
        "SELECT CASE WHEN 1=1 THEN 'ok' ELSE 'bad' END, COALESCE(NULL, NULL, 'third', 'fourth'), CASE WHEN 1=0 THEN 'x' END, NVL2('x', 'yes', 'no') FROM DUAL",
    );
    let classes: Vec<&str> = mixed.iter().map(|(_, dt, _)| class(dt)).collect();
    assert_eq!(classes, vec!["VARCHAR2", "VARCHAR2", "CHAR", "VARCHAR2"]);
    let multibyte = query(&mut s, "SELECT 'ok \u{1f680} done' FROM DUAL");
    assert_eq!(
        multibyte[0].1,
        DataType::Text(trixdb_core::TextType::new(
            trixdb_core::TextKind::Char,
            Some(12),
            true
        )),
        "a literal is sized in AL32UTF8 bytes"
    );
    let session_text = query(
        &mut s,
        "SELECT USER, SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA'), SESSIONTIMEZONE, DBTIMEZONE, CONCAT('x', NULL) FROM DUAL",
    );
    assert!(
        session_text
            .iter()
            .all(|(_, dt, _)| class(dt) == "VARCHAR2"),
        "{session_text:?}"
    );
    assert_eq!(cols[13].2[0], Value::Varchar("abc".into()));
}

#[test]
fn oracle_typed_binds_are_described_as_date_and_number() {
    let mut s = session();
    let date = Value::Timestamp(1_709_212_455_000_000);
    let params = [BoundParam::value(date.clone()).with_data_type(DataType::Date)];
    let execution = s
        .execute_statement_ref(StatementRef::Sql("SELECT :1 FROM DUAL"), &params)
        .unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("rows expected");
    };
    assert_eq!(cursor.schema()[0].data_type, DataType::Date);
    let rows = cursor.into_rows().unwrap();
    assert_eq!(rows[0].values[0], date);

    let params = [BoundParam::value(date).with_data_type(DataType::Date)];
    let execution = s
        .execute_statement_ref(
            StatementRef::Sql("SELECT TO_CHAR(:d + 1, 'YYYY-MM-DD HH24:MI:SS') FROM DUAL"),
            &params,
        )
        .unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("rows expected");
    };
    let rows = cursor.into_rows().unwrap();
    assert_eq!(
        rows[0].values[0],
        Value::Varchar("2024-03-01 13:14:15".into())
    );

    let decimal = trixdb_core::Decimal::try_from(1.25).unwrap();
    let params = [BoundParam::value(Value::Decimal(decimal)).with_data_type(DataType::number())];
    let execution = s
        .execute_statement_ref(StatementRef::Sql("SELECT :1 * 2 FROM DUAL"), &params)
        .unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("rows expected");
    };
    assert_eq!(class(&cursor.schema()[0].data_type), "NUMBER");
    let rows = cursor.into_rows().unwrap();
    assert_eq!(
        rows[0].values[0],
        Value::Decimal(trixdb_core::Decimal::try_from(2.5).unwrap())
    );
}

#[test]
fn oracle_dictionary_columns_report_reference_not_null_metadata() {
    let mut s = session();
    s.execute(
        "CREATE TABLE dd_t (id NUMBER(10) PRIMARY KEY, label VARCHAR2(10) NOT NULL)",
        &[],
    )
    .unwrap();
    let cols = query(
        &mut s,
        "SELECT table_name FROM user_tables WHERE table_name='DD_T'",
    );
    assert_eq!(class(&cols[0].1), "VARCHAR2");
    // The schema alone marks the dictionary column NOT NULL in result metadata;
    // inspect through a fresh query whose cursor has nullable metadata.
    let cursor = s
        .query(
            "SELECT table_name FROM user_tables WHERE table_name='DD_T'",
            &[],
        )
        .unwrap();
    assert!(
        !cursor.schema()[0].nullable,
        "USER_TABLES.TABLE_NAME is NOT NULL"
    );
    let cursor = s
        .query(
            "SELECT column_name, data_length FROM user_tab_columns WHERE table_name='DD_T'",
            &[],
        )
        .unwrap();
    assert!(
        !cursor.schema()[0].nullable,
        "USER_TAB_COLUMNS.COLUMN_NAME is NOT NULL"
    );
    assert!(
        !cursor.schema()[1].nullable,
        "USER_TAB_COLUMNS.DATA_LENGTH is NOT NULL"
    );
}

/// A bind declared NUMBER, as an Oracle driver sends it, keeps the keyed
/// direct path when its value is a number.
#[test]
fn declared_number_binds_keep_the_direct_path() {
    let mut s = session();
    s.execute(
        "CREATE TABLE db_t (id NUMBER(10) PRIMARY KEY, code VARCHAR2(10), n NUMBER)",
        &[],
    )
    .unwrap();
    s.execute("INSERT INTO db_t VALUES (7, '007', 1.5)", &[])
        .unwrap();
    s.execute("INSERT INTO db_t VALUES (8, 'x', 2)", &[])
        .unwrap();
    let run = |s: &mut trixdb_sql::Session, sql: &str, value: Value| {
        let params = [BoundParam::value(value).with_data_type(DataType::number())];
        let before = s.plan_stats();
        let execution = s
            .execute_statement_ref(StatementRef::Sql(sql), &params)
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        let Outcome::Rows(cursor) = execution.outcome else {
            panic!("rows expected");
        };
        let rows: Vec<Vec<Value>> = cursor
            .into_rows()
            .unwrap()
            .into_iter()
            .map(|row| row.values)
            .collect();
        let after = s.plan_stats();
        (rows, after.simple_selects - before.simple_selects)
    };
    let by_key = "SELECT id, code FROM db_t WHERE id = :1";
    let (rows, direct) = run(&mut s, by_key, Value::Int64(7));
    assert_eq!(
        rows,
        vec![vec![Value::Int64(7), Value::Varchar("007".into())]]
    );
    assert_eq!(direct, 1, "a numeric value of a NUMBER bind runs directly");
    let (rows, _) = run(&mut s, by_key, Value::Int64(9));
    assert!(rows.is_empty());
    let (rows, direct) = run(&mut s, by_key, Value::Null);
    assert!(rows.is_empty());
    assert_eq!(direct, 1);
    // A value outside its declared family is refused before it runs.
    let params = [BoundParam::value(Value::Varchar("8".into())).with_data_type(DataType::number())];
    assert!(
        s.execute_statement_ref(StatementRef::Sql(by_key), &params)
            .is_err()
    );
    let (rows, _) = run(&mut s, "SELECT id FROM db_t WHERE n = :1", Value::Int64(2));
    assert_eq!(rows, vec![vec![Value::Int64(8)]]);
}

/// A NUMBER bind meeting a VARCHAR2 column compares as a number, as Oracle
/// converts the column; text bound into a NUMBER column is stored as that
/// number.
#[test]
fn number_and_text_binds_convert_like_oracle() {
    let mut s = session();
    s.execute(
        "CREATE TABLE nv_t (id NUMBER PRIMARY KEY, code VARCHAR2(10), n NUMBER)",
        &[],
    )
    .unwrap();
    s.execute("INSERT INTO nv_t VALUES (7, '007', 1)", &[])
        .unwrap();
    let number = [BoundParam::value(Value::Int64(7)).with_data_type(DataType::number())];
    let execution = s
        .execute_statement_ref(
            StatementRef::Sql("SELECT id FROM nv_t WHERE id = 7 AND code = :1"),
            &number,
        )
        .unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("rows expected");
    };
    let rows = cursor.into_rows().unwrap();
    assert_eq!(rows.len(), 1, "'007' equals 7 as a number");
    let text = [
        BoundParam::value(Value::Int64(8)).with_data_type(DataType::number()),
        BoundParam::value(Value::Varchar("42".into()))
            .with_data_type(DataType::Varchar { max_len: None }),
    ];
    s.execute_statement_ref(
        StatementRef::Sql("INSERT INTO nv_t (id, n) VALUES (:1, :2)"),
        &text,
    )
    .unwrap();
    let cols = query(&mut s, "SELECT n FROM nv_t WHERE id = 8");
    assert_eq!(cols[0].2[0], Value::Int64(42));
    // Text that is no number fails the conversion (ORA-01722), never a
    // silent mismatch.
    s.execute("UPDATE nv_t SET code = 'x' WHERE id = 7", &[])
        .unwrap();
    let failed = s
        .execute_statement_ref(
            StatementRef::Sql("SELECT id FROM nv_t WHERE code = :1"),
            &number,
        )
        .and_then(|execution| match execution.outcome {
            Outcome::Rows(cursor) => cursor.into_rows().map(|_| ()),
            _ => Ok(()),
        });
    assert!(failed.is_err(), "{failed:?}");
}

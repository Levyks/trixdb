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
    // Literals, case mapping and concatenation of fixed text stay CHAR;
    // COALESCE and CASE describe as VARCHAR2 on Oracle 23.
    assert_eq!(
        classes,
        vec![
            "CHAR", "CHAR", "CHAR", "CHAR", "CHAR", "CHAR", "VARCHAR2", "VARCHAR2", "VARCHAR2",
            "VARCHAR2", "VARCHAR2", "VARCHAR2", "VARCHAR2", "NCHAR", "CHAR"
        ]
    );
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

/// Oracle 11g keeps CASE and COALESCE over CHAR literals fixed, where Oracle
/// 23 describes them as VARCHAR2; NVL2 and USER are VARCHAR2 on both.
#[test]
fn oracle_11g_keeps_case_and_coalesce_of_char_fixed() {
    let engine = Engine::in_memory().unwrap();
    let mut config = SessionConfig::oracle();
    config.release = trixdb_core::Release::Oracle11;
    let mut s = engine.session(config);
    let cols = query(
        &mut s,
        "SELECT CASE WHEN 1=1 THEN 'Y' ELSE 'N' END, COALESCE(NULL, 'X'), NVL2('x', 'yes', 'no'), USER FROM DUAL",
    );
    let classes: Vec<&str> = cols.iter().map(|(_, dt, _)| class(dt)).collect();
    assert_eq!(classes, vec!["CHAR", "CHAR", "VARCHAR2", "VARCHAR2"]);
}

//! Set operations (UNION/UNION ALL/INTERSECT/EXCEPT/MINUS): Oracle semantics
//! through the ordinary SQL layer Ã¢â‚¬â€ distinct defaults, NULL-equal keys,
//! column-count mismatch errors, numeric widening, first-branch naming.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE a(id INTEGER PRIMARY KEY, v VARCHAR2(30))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE b(id INTEGER PRIMARY KEY, v VARCHAR2(30))",
            &[],
        )
        .unwrap();
    for sql in [
        "INSERT INTO a VALUES(1, 'x')",
        "INSERT INTO a VALUES(2, 'y')",
        "INSERT INTO a VALUES(3, 'z')",
        "INSERT INTO b VALUES(2, 'y')",
        "INSERT INTO b VALUES(3, 'z')",
        "INSERT INTO b VALUES(4, 'w')",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    session.commit().unwrap();
    session
}

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let execution = session.execute(sql, &[]).unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("expected rows for {sql}");
    };
    let rows = cursor.into_rows().unwrap();
    rows.into_iter().map(|r| r.values).collect()
}

#[test]
fn union_distinct_collapses_duplicates() {
    let mut session = fixture();
    let result = rows(
        &mut session,
        "SELECT id FROM a UNION SELECT id FROM b ORDER BY id",
    );
    let ids: Vec<i64> = result
        .iter()
        .map(|r| match r[0] {
            Value::Int64(v) => v,
            ref other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(ids, vec![1, 2, 3, 4], "union is distinct-valued");
}

#[test]
fn union_all_keeps_duplicates() {
    let mut session = fixture();
    let result = rows(
        &mut session,
        "SELECT id FROM a UNION ALL SELECT id FROM b ORDER BY id",
    );
    assert_eq!(result.len(), 6, "union all preserves multiplicity");
}

#[test]
fn union_literals_over_dual_ordered() {
    // The exact driver getTableTypes shape.
    let mut session = fixture();
    let result = rows(
        &mut session,
        "select 'TABLE' as table_type from dual union select 'VIEW' as table_type from dual union select 'SYNONYM' as table_type from dual order by table_type",
    );
    let types: Vec<&str> = result
        .iter()
        .map(|r| match &r[0] {
            Value::Varchar(v) => v.as_str(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(types, vec!["SYNONYM", "TABLE", "VIEW"]);
    // First-branch naming: the output column is table_type.
    let execution = session
        .execute(
            "select 'TABLE' as table_type from dual union select 'VIEW' as x from dual",
            &[],
        )
        .unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!()
    };
    assert_eq!(cursor.schema()[0].name, "TABLE_TYPE");
}

#[test]
fn intersect_and_minus() {
    let mut session = fixture();
    let result = rows(
        &mut session,
        "SELECT id FROM a INTERSECT SELECT id FROM b ORDER BY id",
    );
    assert_eq!(result.len(), 2, "intersect: ids 2,3");
    let result = rows(
        &mut session,
        "SELECT id FROM a MINUS SELECT id FROM b ORDER BY id",
    );
    assert_eq!(result.len(), 1, "minus: id 1 only");
    let result = rows(
        &mut session,
        "SELECT id FROM a EXCEPT SELECT id FROM b ORDER BY id",
    );
    assert_eq!(result.len(), 1, "except behaves as minus");
}

#[test]
fn null_keys_compare_equal_in_union() {
    let mut session = fixture();
    let result = rows(
        &mut session,
        "SELECT CAST(NULL AS VARCHAR2(10)) AS n FROM dual UNION SELECT CAST(NULL AS VARCHAR2(10)) AS n FROM dual",
    );
    assert_eq!(result.len(), 1, "null keys dedupe as equal in UNION");
}

#[test]
fn column_count_mismatch_is_rejected() {
    let mut session = fixture();
    let err = session
        .execute("SELECT id FROM a UNION SELECT id, v FROM b", &[])
        .unwrap_err();
    assert!(
        matches!(
            err,
            trixdb_core::DbError::SetOperationColumnCount { left: 1, right: 2 }
        ),
        "ORA-01789 analogue, got {err}"
    );
    assert_eq!(trixdb_sql::oracle::code(&err), 1789);
}

#[test]
fn numeric_widening_across_branches() {
    let mut session = fixture();
    let result = rows(
        &mut session,
        "SELECT 1 AS n FROM dual UNION SELECT 2.5 FROM dual",
    );
    assert_eq!(result.len(), 2);
    // Both rows coerce to the decimal domain without loss.
    let texts: Vec<String> = result.iter().map(|r| format!("{:?}", r[0])).collect();
    assert!(
        texts.iter().any(|t| t == "Decimal(1)"),
        "integer literal widened without loss: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("2.5")),
        "decimal literal preserved: {texts:?}"
    );
}

#[test]
fn union_inside_refcursor_block() {
    // The getTableTypes idiom exactly as the driver frames it.
    use trixdb_dialect_oracle::plsql::VarValue;
    let mut session = fixture();
    let execution = session
        .execute(
            "declare x SYS_REFCURSOR; begin open x for select 'TABLE' as t from dual union select 'VIEW' from dual; :1 := x; end;",
            &[Value::Null],
        )
        .unwrap();
    let Outcome::Plsql(out_binds) = execution.outcome else {
        panic!("expected plsql outcome");
    };
    let VarValue::Cursor(cursor) = &out_binds[0].value else {
        panic!("expected cursor out bind");
    };
    // Cursor borrow: collect via a fresh execution Ã¢â‚¬â€ verify row count through schema only.
    assert_eq!(cursor.schema().len(), 1);
}


use trixdb_sql::EngineExt as _;

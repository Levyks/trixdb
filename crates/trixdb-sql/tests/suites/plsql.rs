//! Anonymous PL/SQL block execution (P7a): the driver idiom of DECLARE /
//! assignments / OPEN-FOR / out-bind capture, exercised through the ordinary
//! session execution surface. Variable substitution is real host-variable
//! semantics â€” the substituted values behave as data, never as text.

use trixdb_core::Value;
use trixdb_sql::plsql::VarValue;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

async fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE items(id INTEGER PRIMARY KEY, owner VARCHAR2(30), name VARCHAR2(30))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO items VALUES(1, 'SCOTT', 'alpha')",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO items VALUES(2, 'SCOTT', 'beta')",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO items VALUES(3, 'SYS', 'gamma')",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();
    session
}

/// Run a block and return its out binds.
async fn run_block(
    session: &mut trixdb_sql::Session,
    sql: &str,
    binds: &[Value],
) -> Vec<trixdb_sql::plsql::PlsqlOutBind> {
    let Outcome::Plsql(out_binds) = session
        .execute(sql, binds)
        .await
        .unwrap_or_else(|e| panic!("block failed: {e}\n{sql}"))
        .outcome
    else {
        panic!("expected Plsql outcome for {sql}");
    };
    out_binds
}

#[tokio::test]
async fn driver_idiom_open_for_returns_cursor_rows() {
    let mut session = fixture().await;
    // The exact ojdbc getTables/getColumns shape: declared inputs assigned
    // from binds, OPEN-FOR over a WHERE filtered by the variables, refcursor
    // captured into an out bind.
    let block = "declare in_owner varchar2(256) := null;\n\
                 xyzzy SYS_REFCURSOR;\n\
                 begin\n\
                 in_owner := :1;\n\
                 open xyzzy for SELECT id, name FROM items WHERE owner = in_owner ORDER BY id;\n\
                 :2 := xyzzy;\n\
                 end;";
    let mut out = run_block(&mut session, block, &[Value::Varchar("SCOTT".into()), Value::Null]).await;
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].label, "2");
    let bind = out.remove(0);
    let VarValue::Cursor(mut cursor) = bind.value else {
        panic!("out bind must carry the refcursor");
    };
    let mut rows = Vec::new();
    while let Some(row) = cursor.next_row().unwrap() {
        rows.push(row.values);
    }
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][1], Value::Varchar("alpha".into()));
    assert_eq!(rows[1][1], Value::Varchar("beta".into()));
}

#[tokio::test]
async fn variable_substitution_is_case_insensitive_and_typed() {
    let mut session = fixture().await;
    // PL/SQL variables are case-insensitive: declared lowercase, referenced
    // uppercase in the query. Numeric comparison stays numeric â€” the string
    // '1' would match nothing if substitution were textual.
    let block = "declare in_id number;\n\
                 xyzzy sys_refcursor;\n\
                 begin\n\
                 in_id := :1;\n\
                 open xyzzy for select name from items where id = IN_ID;\n\
                 :2 := xyzzy;\n\
                 end;";
    let mut out = run_block(&mut session, block, &[Value::Int64(1), Value::Null]).await;
    let VarValue::Cursor(mut cursor) = out.remove(0).value else {
        panic!("out bind must carry the refcursor");
    };
    let row = cursor.next_row().unwrap().expect("one row");
    assert_eq!(row.values[0], Value::Varchar("alpha".into()));
    assert!(cursor.next_row().unwrap().is_none());
}

#[tokio::test]
async fn scalar_out_binds_carry_values() {
    let mut session = fixture().await;
    let block = "declare x number := 41;\n\
                 begin\n\
                 x := x + 0;\n\
                 end;";
    // Arithmetic is outside the subset â€” honest unsupported error.
    let err = session.execute(block, &[]).await.unwrap_err();
    assert!(
        err.to_string().contains("not implemented") || err.to_string().contains("unsupported"),
        "unexpected error: {err}"
    );

    let block = "declare x number := 41;\n\
                 begin\n\
                 :1 := x;\n\
                 end;";
    let out = run_block(&mut session, block, &[Value::Null]).await;
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].label, "1");
    let VarValue::Scalar(Value::Int64(41)) = &out[0].value else {
        panic!("expected scalar 41, got {:?}", out[0].value);
    };
}

#[tokio::test]
async fn begin_only_block_without_declare() {
    let mut session = fixture().await;
    let block = "begin\n\
                 :1 := :2;\n\
                 end;";
    let out = run_block(
        &mut session,
        block,
        &[Value::Null, Value::Varchar("hello".into())],
    )
    .await;
    assert_eq!(out.len(), 1);
    let VarValue::Scalar(Value::Varchar(s)) = &out[0].value else {
        panic!("expected scalar hello");
    };
    assert_eq!(s, "hello");
}

#[tokio::test]
async fn null_statement_and_defaults() {
    let mut session = fixture().await;
    let block = "declare x varchar2(10) := 'abc';\n\
                 begin\n\
                 null;\n\
                 :1 := x;\n\
                 end;";
    let out = run_block(&mut session, block, &[Value::Null]).await;
    let VarValue::Scalar(Value::Varchar(s)) = &out[0].value else {
        panic!("expected scalar abc");
    };
    assert_eq!(s, "abc");
}

#[tokio::test]
async fn undeclared_variable_fails_honestly() {
    let mut session = fixture().await;
    let block = "begin\n\
                 ghost := :1;\n\
                 end;";
    let err = session
        .execute(block, &[Value::Null])
        .await
        .unwrap_err();
    assert!(
        matches!(err, trixdb_core::DbError::PlsqlCompile(_))
            && err.to_string().contains("must be declared"),
        "unexpected: {err}"
    );
    assert_eq!(trixdb_core::codes::oracle(&err), 6550);
}

#[tokio::test]
async fn control_flow_is_rejected_not_silently_skipped() {
    let mut session = fixture().await;
    let block = "begin\n\
                 if 1 = 1 then null; end if;\n\
                 end;";
    let err = session.execute(block, &[]).await.unwrap_err();
    assert!(
        err.to_string().contains("not implemented") || err.to_string().contains("unsupported"),
        "unexpected: {err}"
    );
}

#[tokio::test]
async fn non_block_sql_is_unaffected() {
    let mut session = fixture().await;
    // Statements whose first word is not DECLARE/BEGIN never route to the
    // block executor â€” including ones merely containing those words.
    let Outcome::Rows(_) = session
        .execute("SELECT name FROM items WHERE name = 'begin'", &[])
        .await
        .unwrap()
        .outcome
    else {
        panic!("expected rows");
    };
}

#[tokio::test]
async fn substitution_never_touches_string_literals() {
    let mut session = fixture().await;
    // A string literal sharing the variable's spelling must survive: the
    // substitution operates on the AST, not on text.
    let block = "declare in_owner varchar2(30);\n\
                 xyzzy sys_refcursor;\n\
                 begin\n\
                 in_owner := :1;\n\
                 open xyzzy for select id from items where name = 'in_owner' or owner = in_owner;\n\
                 :2 := xyzzy;\n\
                 end;";
    let mut out = run_block(&mut session, block, &[Value::Varchar("SYS".into()), Value::Null]).await;
    let VarValue::Cursor(mut cursor) = out.remove(0).value else {
        panic!("cursor expected");
    };
    // No row has name 'in_owner'; owner SYS matches id 3.
    let row = cursor.next_row().unwrap().expect("one row");
    assert_eq!(row.values[0], Value::Int64(3));
    assert!(cursor.next_row().unwrap().is_none());
}

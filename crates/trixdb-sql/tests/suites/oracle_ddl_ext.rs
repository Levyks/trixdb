//! Oracle DDL & Types Milestone 2.2 verification suite.
//!
//! Exercises end-to-end Session paths (CTAS, GTT, identity columns, virtual
//! columns, Oracle types, ORA-12899) plus the `ddl` parser/executor entrypoints
//! (`alter_table`, `alter_sequence`, `comment_on_*`, `*_synonym`,
//! `parse_oracle_ddl_statement`, `preprocess_oracle_ddl`) for coordinator
//! wiring.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::{DataType, DbError, Value};
use trixdb_dialect_oracle::ddl::{
    OracleDdlCommand, parse_oracle_ddl_statement, preprocess_oracle_ddl,
};
use trixdb_sql::catalog::{IdentityGeneration, TempTableScope};
use trixdb_sql::ddl::{
    alter_table, create_table_with_hints, drop_object, execute_comment, execute_oracle_ddl_command,
};
use trixdb_sql::prepared::Outcome;
use trixdb_sql::{Engine, LanguageState, SessionConfig};

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut cursor) = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .outcome
    else {
        panic!("expected rows for `{sql}`");
    };
    let mut out = Vec::new();
    while let Some(row) = cursor.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn run_ddl_via_entrypoints(engine: &Engine, cfg: &LanguageState, sql: &str) {
    let storage = engine.storage();
    let catalog = engine.catalog();
    let mut txn = storage.begin().unwrap();
    let state = catalog.pin();
    let compiler = trixdb_sql::compiler::SqlCompiler;
    if let Some(cmd) = parse_oracle_ddl_statement(sql).unwrap() {
        execute_oracle_ddl_command(&mut txn, storage, &state, cfg, &cmd, sql, &compiler).unwrap();
    } else {
        let pre = preprocess_oracle_ddl(sql).unwrap();
        let text = pre.as_ref().map(|p| p.sql.as_str()).unwrap_or(sql);
        let hints = pre.as_ref().map(|p| &p.hints);
        let parsed = sqlparser::parser::Parser::parse_sql(
            trixdb_dialect_oracle::grammar_dialect(),
            text,
        )
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
        match &parsed {
            sqlparser::ast::Statement::CreateTable(c) => {
                create_table_with_hints(
                    &mut txn,
                    storage,
                    &state,
                    cfg,
                    &trixdb_sql::rights::RightsContext::trusted(state.clone()),
                    c,
                    None,
                    hints,
                    sql,
                    &compiler,
                )
                .unwrap();
            }
            sqlparser::ast::Statement::AlterTable(a) => {
                alter_table(&mut txn, storage, &state, cfg, a, sql, &compiler).unwrap();
            }
            sqlparser::ast::Statement::Comment {
                object_type,
                object_name,
                comment,
                ..
            } => {
                execute_comment(
                    &mut txn,
                    &state,
                    cfg,
                    object_type,
                    object_name,
                    comment.as_deref(),
                )
                .unwrap();
            }
            sqlparser::ast::Statement::Drop {
                object_type,
                if_exists,
                names,
                cascade,
                ..
            } => {
                drop_object(
                    &mut txn,
                    &state,
                    cfg,
                    object_type,
                    *if_exists,
                    names,
                    *cascade,
                )
                .unwrap();
            }
            other => panic!("unexpected statement: {other}"),
        }
    }
    txn.commit().unwrap();
    // Reload catalog view or verify via storage reopen / catalog API.
    let _ = engine;
}

#[test]
fn ctas_end_to_end_and_connect_by_level() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE people (id NUMBER(10) PRIMARY KEY, name VARCHAR2(30), team_id NUMBER(10))",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO people VALUES (1, 'Ada', 1)", &[])
        .unwrap();
    session
        .execute("INSERT INTO people VALUES (2, 'Grace', 1)", &[])
        .unwrap();
    session
        .execute("INSERT INTO people VALUES (3, 'Linus', 2)", &[])
        .unwrap();
    session.commit().unwrap();

    session
        .execute(
            "CREATE TABLE ctas_demo AS SELECT id, name FROM people WHERE team_id = 2",
            &[],
        )
        .unwrap();
    assert_eq!(
        rows(&mut session, "SELECT name FROM ctas_demo"),
        vec![vec![Value::Varchar("Linus".into())]]
    );

    session
        .execute(
            "CREATE TABLE nums AS SELECT LEVEL AS n, 'row ' || LEVEL AS label FROM DUAL CONNECT BY LEVEL <= 5",
            &[],
        )
        .unwrap();
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*), MIN(n), MAX(n) FROM nums"),
        vec![vec![Value::Int64(5), Value::Int64(1), Value::Int64(5)]]
    );
}

#[test]
fn global_temporary_table_and_identity_autofill_end_to_end() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());

    session
        .execute(
            "CREATE GLOBAL TEMPORARY TABLE gtt_demo (id NUMBER) ON COMMIT PRESERVE ROWS",
            &[],
        )
        .unwrap();
    let gtt = engine.catalog().table("DEFAULT", "GTT_DEMO").unwrap();
    assert_eq!(
        engine.catalog().pin().temporary_scope(gtt.id),
        Some(TempTableScope::PreserveRows)
    );
    session
        .execute("INSERT INTO gtt_demo (id) VALUES (42)", &[])
        .unwrap();
    session.commit().unwrap();
    assert_eq!(
        rows(&mut session, "SELECT id FROM gtt_demo"),
        vec![vec![Value::Int64(42)]]
    );

    session
        .execute(
            "CREATE TABLE id_tbl (id NUMBER GENERATED ALWAYS AS IDENTITY PRIMARY KEY, label VARCHAR2(20))",
            &[],
        )
        .unwrap();
    let id_tbl = engine.catalog().table("DEFAULT", "ID_TBL").unwrap();
    let id_meta = engine
        .catalog()
        .pin()
        .column_identity(id_tbl.id, "ID")
        .unwrap()
        .clone();
    assert_eq!(id_meta.generation, IdentityGeneration::Always);
    session
        .execute("INSERT INTO id_tbl (label) VALUES ('a')", &[])
        .unwrap();
    session
        .execute("INSERT INTO id_tbl (label) VALUES ('b')", &[])
        .unwrap();
    assert_eq!(
        rows(&mut session, "SELECT id, label FROM id_tbl ORDER BY id"),
        vec![
            vec![Value::Int64(1), Value::Varchar("a".into())],
            vec![Value::Int64(2), Value::Varchar("b".into())],
        ]
    );

    session
        .execute(
            "CREATE TABLE id_def (id NUMBER GENERATED BY DEFAULT AS IDENTITY, label VARCHAR2(20))",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO id_def (label) VALUES ('x')", &[])
        .unwrap();
    assert_eq!(
        rows(&mut session, "SELECT id FROM id_def"),
        vec![vec![Value::Int64(1)]]
    );
}

#[test]
fn virtual_column_and_oracle_types_and_ora_12899() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());

    session
        .execute(
            "CREATE TABLE vc_demo (price NUMBER, qty NUMBER, total NUMBER GENERATED ALWAYS AS (price * qty) VIRTUAL)",
            &[],
        )
        .unwrap();
    let vc = engine.catalog().table("DEFAULT", "VC_DEMO").unwrap();
    assert_eq!(
        engine.catalog().pin().column_generated_expr(vc.id, "TOTAL"),
        Some("price * qty")
    );

    session
        .execute(
            "CREATE TABLE all_types (c1 CLOB, c2 RAW(16), c3 NVARCHAR2(20), c4 NCHAR(5), c5 BINARY_FLOAT, c6 BINARY_DOUBLE, c7 LONG)",
            &[],
        )
        .unwrap();
    let at = engine.catalog().table("DEFAULT", "ALL_TYPES").unwrap();
    assert_eq!(at.columns[0].data_type, DataType::CLOB);
    assert_eq!(at.columns[1].data_type, DataType::Bytes);
    assert_eq!(
        at.columns[2].data_type,
        DataType::Varchar { max_len: Some(20) }
    );
    assert_eq!(
        at.columns[3].data_type,
        DataType::Varchar { max_len: Some(5) }
    );
    assert_eq!(at.columns[4].data_type, DataType::Float64);
    assert_eq!(at.columns[5].data_type, DataType::Float64);
    assert_eq!(at.columns[6].data_type, DataType::Varchar { max_len: None });

    session
        .execute("CREATE TABLE ddl_len (label VARCHAR2(4))", &[])
        .unwrap();
    let err = session
        .execute("INSERT INTO ddl_len (label) VALUES ('toolong')", &[])
        .unwrap_err();
    assert!(
        matches!(err, DbError::ValueTooLong { .. })
            && trixdb_sql::oracle::code(&err) == 12899,
        "got {err:?}"
    );
}

#[test]
fn parser_and_preprocessor_entrypoints_cover_oracle_ddl_extensions() {
    let pre = preprocess_oracle_ddl(
        "CREATE TABLE don_demo (id NUMBER, v VARCHAR2(10) DEFAULT ON NULL 'dflt' NOT NULL) TABLESPACE users PCTFREE 10 STORAGE (INITIAL 64K) LOGGING PARALLEL 4 SEGMENT CREATION IMMEDIATE",
    )
    .unwrap()
    .unwrap();
    assert_eq!(pre.hints.default_on_null_columns, vec!["V"]);
    assert!(sqlparser::parser::Parser::parse_sql(trixdb_dialect_oracle::grammar_dialect(), &pre.sql).is_ok());

    assert!(matches!(
        parse_oracle_ddl_statement("COMMENT ON TABLE people IS 'staff'").unwrap(),
        Some(OracleDdlCommand::CommentOnTable { .. })
    ));
    assert!(matches!(
        parse_oracle_ddl_statement("COMMENT ON COLUMN people.name IS 'full name'").unwrap(),
        Some(OracleDdlCommand::CommentOnColumn { .. })
    ));
    assert!(matches!(
        parse_oracle_ddl_statement("CREATE OR REPLACE SYNONYM t_syn FOR teams").unwrap(),
        Some(OracleDdlCommand::CreateSynonym {
            or_replace: true,
            public: false,
            ..
        })
    ));
    assert!(matches!(
        parse_oracle_ddl_statement("DROP SYNONYM t_syn").unwrap(),
        Some(OracleDdlCommand::DropSynonym { .. })
    ));
    assert!(matches!(
        parse_oracle_ddl_statement("ALTER SEQUENCE s1 INCREMENT BY 2 MAXVALUE 50 NOCYCLE").unwrap(),
        Some(OracleDdlCommand::AlterSequence { .. })
    ));
    assert!(matches!(
        parse_oracle_ddl_statement("ALTER TABLE alt_demo ADD (label VARCHAR2(20) DEFAULT 'x')")
            .unwrap(),
        Some(OracleDdlCommand::AlterTable(_))
    ));
    assert!(matches!(
        parse_oracle_ddl_statement("ALTER TABLE mod_demo MODIFY (label DEFAULT 'revised')")
            .unwrap(),
        Some(OracleDdlCommand::AlterTable(_))
    ));
    assert!(matches!(
        parse_oracle_ddl_statement("ALTER TABLE drop_cols DROP (a, b)").unwrap(),
        Some(OracleDdlCommand::AlterTable(_))
    ));
    assert!(matches!(
        parse_oracle_ddl_statement("ALTER TABLE unused_cols SET UNUSED (obsolete)").unwrap(),
        Some(OracleDdlCommand::AlterTable(_))
    ));

    // Persistence roundtrip check for comment & synonym via reload.
    let engine = Engine::in_memory().unwrap();
    let cfg = LanguageState::oracle();
    engine
        .session(SessionConfig::oracle())
        .execute("CREATE TABLE t1 (id NUMBER)", &[])
        .unwrap();
    run_ddl_via_entrypoints(&engine, &cfg, "COMMENT ON TABLE t1 IS 'hello'");
    run_ddl_via_entrypoints(&engine, &cfg, "CREATE SYNONYM s1 FOR t1");
    let reloaded = trixdb_sql::catalog::Catalog::load(engine.storage()).unwrap();
    assert_eq!(
        reloaded.table_comment("DEFAULT", "T1").as_deref(),
        Some("hello")
    );
    assert_eq!(
        reloaded.resolve_synonym_target("DEFAULT", "S1"),
        Some(("DEFAULT".into(), "T1".into()))
    );
}


use trixdb_sql::EngineExt as _;

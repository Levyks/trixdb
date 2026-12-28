//! Staged PL/SQL anonymous block execution tests (Milestone 2.2):
//! control flow, loops, nested blocks, %TYPE / %ROWTYPE, explicit & inline
//! cursors, WHERE CURRENT OF, exception handling, PRAGMA EXCEPTION_INIT,
//! RAISE_APPLICATION_ERROR, SQLCODE/SQLERRM, EXECUTE IMMEDIATE, and built-in
//! packages (DBMS_OUTPUT, DBMS_STATS, DBMS_METADATA, DBMS_LOB) executed
//! against a real trixdb-sql Engine and Session via ProceduralHost.

#[allow(unused_imports)]
use trixdb_core::{ColumnMeta, DbError, Row, Value};
use trixdb_engine::result::Outcome;
use trixdb_sql::dialect::oracle::plsql::{
    OutputBuffer, PlsqlOutBind, ProceduralHost, VarValue, execute_block_with_host,
};
use trixdb_sql::{Engine, Session, SessionConfig};

struct SessionHost<'a> {
    session: &'a mut Session,
    output: OutputBuffer,
    schema: String,
}

impl<'a> SessionHost<'a> {
    fn new(session: &'a mut Session) -> Self {
        let schema = session.config().schema.clone();
        Self {
            session,
            output: OutputBuffer::new(),
            schema,
        }
    }
}

impl<'a> ProceduralHost for SessionHost<'a> {
    fn numbered_binds(&self) -> bool {
        true
    }

    fn query_rows(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
        let exec = self.session.execute(sql, binds)?;
        match exec.outcome {
            Outcome::Call(_) => panic!("expected a PL/SQL outcome"),
            Outcome::Rows(cursor) => {
                let schema = cursor.schema().to_vec();
                let rows = cursor.into_rows()?;
                Ok((schema, rows))
            }
            _ => Err(DbError::Internal(
                "expected row result from query_rows".into(),
            )),
        }
    }

    fn execute_sql(&mut self, sql: &str, binds: &[Value]) -> Result<u64, DbError> {
        let exec = self.session.execute(sql, binds)?;
        match exec.outcome {
            Outcome::Mutation(m) => Ok(m.affected),
            Outcome::Command => Ok(0),
            Outcome::Rows(c) => Ok(c.into_rows()?.len() as u64),
            Outcome::Plsql(_) | Outcome::Call(_) => Ok(0),
        }
    }

    fn output(&mut self) -> &mut OutputBuffer {
        &mut self.output
    }

    fn schema_name(&self) -> &str {
        &self.schema
    }

    fn gather_table_stats(&mut self, schema: &str, table: &str) -> Result<(), DbError> {
        self.session
            .execute(&format!("ANALYZE TABLE \"{schema}\".\"{table}\""), &[])
            .map(|_| ())
    }
}

fn fixture() -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE people (id INTEGER PRIMARY KEY, name VARCHAR2(50), team_id INTEGER)",
            &[],
        )
        .unwrap();
    for (id, name, team_id) in [
        (1, "Ada", 1),
        (2, "Grace", 1),
        (3, "Linus", 2),
        (4, "Alan", 2),
    ] {
        session
            .execute(
                "INSERT INTO people VALUES (:1, :2, :3)",
                &[
                    Value::Int64(id),
                    Value::Varchar(name.into()),
                    Value::Int64(team_id),
                ],
            )
            .unwrap();
    }
    session.commit().unwrap();
    session
}

fn run_staged(
    session: &mut Session,
    sql: &str,
    binds: &[Value],
) -> Result<(Vec<PlsqlOutBind>, Vec<String>), DbError> {
    let mut host = SessionHost::new(session);
    let out = execute_block_with_host(&mut host, sql, binds)?;
    let lines = host.output().lines();
    Ok((out, lines))
}

fn query_single_scalar(session: &mut Session, sql: &str) -> Value {
    let Outcome::Rows(cursor) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let rows = cursor.into_rows().unwrap();
    rows[0].values[0].clone()
}

#[test]
fn staged_noop_and_dbms_output() {
    let mut session = fixture();
    let (out, _) = run_staged(&mut session, "BEGIN NULL; END;", &[]).unwrap();
    assert!(out.is_empty());

    let (_, lines) = run_staged(
        &mut session,
        "BEGIN DBMS_OUTPUT.PUT('hel'); DBMS_OUTPUT.PUT_LINE('lo'); DBMS_OUTPUT.NEW_LINE; END;",
        &[],
    )
    .unwrap();
    assert_eq!(lines, vec!["hello".to_string(), String::new()]);

    let (out, lines2) = run_staged(
        &mut session,
        "DECLARE l VARCHAR2(100); st INT; BEGIN DBMS_OUTPUT.PUT_LINE('first'); DBMS_OUTPUT.PUT_LINE('second'); DBMS_OUTPUT.GET_LINE(l, st); :1 := l; :2 := st; END;",
        &[Value::Null, Value::Null],
    )
    .unwrap();
    assert!(matches!(&out[0].value, VarValue::Scalar(Value::Varchar(s)) if s == "first"));
    assert!(matches!(out[1].value, VarValue::Scalar(Value::Int64(0))));
    assert_eq!(lines2, vec!["second".to_string()]);
}

#[test]
fn staged_declares_assigns_and_execute_immediate_ddl() {
    let mut session = fixture();
    let (out, _) = run_staged(
        &mut session,
        "DECLARE v NUMBER; BEGIN v := 1 + 1; :1 := v; END;",
        &[Value::Null],
    )
    .unwrap();
    assert!(matches!(out[0].value, VarValue::Scalar(Value::Int64(2))));

    run_staged(
        &mut session,
        "BEGIN EXECUTE IMMEDIATE 'CREATE TABLE ei_tbl (id INT)'; END;",
        &[],
    )
    .unwrap();
    let tbl = query_single_scalar(
        &mut session,
        "SELECT table_name FROM user_tables WHERE table_name = 'EI_TBL'",
    );
    assert_eq!(tbl, Value::Varchar("EI_TBL".into()));
}

#[test]
fn staged_select_into_and_exceptions() {
    let mut session = fixture();
    let (out, _) = run_staged(
        &mut session,
        "DECLARE n NUMBER; BEGIN SELECT COUNT(*) INTO n FROM people; :1 := n; END;",
        &[Value::Null],
    )
    .unwrap();
    assert!(matches!(out[0].value, VarValue::Scalar(Value::Int64(4))));

    // NO_DATA_FOUND
    session.execute("CREATE TABLE plq_n (v INT)", &[]).unwrap();
    run_staged(
        &mut session,
        "DECLARE x INT; BEGIN SELECT v INTO x FROM plq_n WHERE v = 999; EXCEPTION WHEN NO_DATA_FOUND THEN INSERT INTO plq_n VALUES (7); END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT v FROM plq_n"),
        Value::Int64(7)
    );

    // TOO_MANY_ROWS
    let (out_tmr, _) = run_staged(
        &mut session,
        "DECLARE x INT; BEGIN SELECT id INTO x FROM people; EXCEPTION WHEN TOO_MANY_ROWS THEN :1 := SQLCODE; END;",
        &[Value::Null],
    )
    .unwrap();
    assert!(matches!(
        out_tmr[0].value,
        VarValue::Scalar(Value::Int64(-1422))
    ));

    // DUP_VAL_ON_INDEX
    session
        .execute("CREATE TABLE plq_u (id INT PRIMARY KEY)", &[])
        .unwrap();
    session
        .execute("INSERT INTO plq_u VALUES (1)", &[])
        .unwrap();
    run_staged(
        &mut session,
        "BEGIN INSERT INTO plq_u VALUES (1); EXCEPTION WHEN DUP_VAL_ON_INDEX THEN INSERT INTO plq_u VALUES (2); END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT COUNT(*) FROM plq_u"),
        Value::Int64(2)
    );
}

#[test]
fn staged_control_flow_loops_and_case() {
    let mut session = fixture();
    session
        .execute("CREATE TABLE plq_loop (n INT)", &[])
        .unwrap();
    run_staged(
        &mut session,
        "BEGIN FOR i IN 1..3 LOOP INSERT INTO plq_loop VALUES (i); END LOOP; END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT SUM(n) FROM plq_loop"),
        Value::Int64(6)
    );

    session.execute("CREATE TABLE plq_wh (n INT)", &[]).unwrap();
    run_staged(
        &mut session,
        "DECLARE i INT := 1; BEGIN WHILE i <= 3 LOOP INSERT INTO plq_wh VALUES (i); i := i + 1; END LOOP; END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT SUM(n) FROM plq_wh"),
        Value::Int64(6)
    );

    session.execute("CREATE TABLE plq_ew (n INT)", &[]).unwrap();
    run_staged(
        &mut session,
        "DECLARE i INT := 0; BEGIN LOOP i := i + 1; EXIT WHEN i > 3; INSERT INTO plq_ew VALUES (i); END LOOP; END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT SUM(n) FROM plq_ew"),
        Value::Int64(6)
    );

    session
        .execute("CREATE TABLE plq_cs (label VARCHAR2(20))", &[])
        .unwrap();
    run_staged(
        &mut session,
        "DECLARE n INT := 2; BEGIN CASE n WHEN 1 THEN INSERT INTO plq_cs VALUES ('one'); WHEN 2 THEN INSERT INTO plq_cs VALUES ('two'); ELSE INSERT INTO plq_cs VALUES ('other'); END CASE; END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT label FROM plq_cs"),
        Value::Varchar("two".into())
    );
}

#[test]
fn staged_rowtype_type_and_cursors() {
    let mut session = fixture();
    session
        .execute("CREATE TABLE plq_rt (id INT, name VARCHAR2(50))", &[])
        .unwrap();
    run_staged(
        &mut session,
        "DECLARE r people%ROWTYPE; BEGIN SELECT * INTO r FROM people WHERE id = 1; INSERT INTO plq_rt (id, name) VALUES (r.id, r.name); END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT name FROM plq_rt WHERE id = 1"),
        Value::Varchar("Ada".into())
    );

    // Explicit cursor FOR loop
    session
        .execute("CREATE TABLE plq_cur (n INT)", &[])
        .unwrap();
    run_staged(
        &mut session,
        "DECLARE CURSOR c IS SELECT id FROM people ORDER BY id; BEGIN FOR rec IN c LOOP INSERT INTO plq_cur VALUES (rec.id); END LOOP; END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT SUM(n) FROM plq_cur"),
        Value::Int64(10)
    );

    // Explicit OPEN / FETCH / CLOSE + %TYPE
    session
        .execute("CREATE TABLE plq_of (v VARCHAR2(50))", &[])
        .unwrap();
    run_staged(
        &mut session,
        "DECLARE CURSOR c IS SELECT name FROM people ORDER BY id; nm people.name%TYPE; BEGIN OPEN c; FETCH c INTO nm; CLOSE c; INSERT INTO plq_of VALUES (nm); END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT v FROM plq_of"),
        Value::Varchar("Ada".into())
    );

    // Inline cursor FOR loop
    session
        .execute("CREATE TABLE plq_inl (n INT)", &[])
        .unwrap();
    run_staged(
        &mut session,
        "BEGIN FOR rec IN (SELECT id FROM people WHERE id <= 3) LOOP INSERT INTO plq_inl VALUES (rec.id); END LOOP; END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT SUM(n) FROM plq_inl"),
        Value::Int64(6)
    );
}

#[test]
fn staged_where_current_of_non_pk_and_pk_tables() {
    let mut session = fixture();
    // Non-PK table (uses hidden _ROWID)
    session
        .execute("CREATE TABLE plq_wco (id INT, name VARCHAR2(20))", &[])
        .unwrap();
    session
        .execute("INSERT INTO plq_wco VALUES (1, 'a')", &[])
        .unwrap();
    session
        .execute("INSERT INTO plq_wco VALUES (2, 'b')", &[])
        .unwrap();
    session
        .execute("INSERT INTO plq_wco VALUES (3, 'c')", &[])
        .unwrap();
    run_staged(
        &mut session,
        "DECLARE CURSOR c IS SELECT id FROM plq_wco FOR UPDATE; BEGIN FOR rec IN c LOOP UPDATE plq_wco SET name = 'x' WHERE CURRENT OF c; END LOOP; END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(
            &mut session,
            "SELECT COUNT(*) FROM plq_wco WHERE name = 'x'"
        ),
        Value::Int64(3)
    );

    // PK table (uses primary key columns)
    session
        .execute(
            "CREATE TABLE plq_wco_pk (id INT PRIMARY KEY, name VARCHAR2(20))",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO plq_wco_pk VALUES (10, 'p')", &[])
        .unwrap();
    session
        .execute("INSERT INTO plq_wco_pk VALUES (20, 'q')", &[])
        .unwrap();
    run_staged(
        &mut session,
        "DECLARE CURSOR c IS SELECT id FROM plq_wco_pk FOR UPDATE; BEGIN FOR rec IN c LOOP IF rec.id = 20 THEN UPDATE plq_wco_pk SET name = 'z' WHERE CURRENT OF c; END IF; END LOOP; END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT name FROM plq_wco_pk WHERE id = 20"),
        Value::Varchar("z".into())
    );
}

#[test]
fn staged_nested_scope_pragmas_and_raise_application_error() {
    let mut session = fixture();
    session.execute("CREATE TABLE plq_nb (n INT)", &[]).unwrap();
    run_staged(
        &mut session,
        "DECLARE x INT := 1; BEGIN DECLARE y INT := 10; BEGIN INSERT INTO plq_nb VALUES (x + y); END; END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT n FROM plq_nb"),
        Value::Int64(11)
    );

    session
        .execute("CREATE TABLE plq_ei (msg VARCHAR2(50))", &[])
        .unwrap();
    run_staged(
        &mut session,
        "DECLARE e_custom EXCEPTION; PRAGMA EXCEPTION_INIT(e_custom, -20055); BEGIN BEGIN RAISE_APPLICATION_ERROR(-20055, 'boom'); EXCEPTION WHEN e_custom THEN INSERT INTO plq_ei VALUES ('caught'); END; END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT msg FROM plq_ei"),
        Value::Varchar("caught".into())
    );

    run_staged(
        &mut session,
        "DECLARE PRAGMA AUTONOMOUS_TRANSACTION; BEGIN NULL; END;",
        &[],
    )
    .unwrap();

    let err = run_staged(
        &mut session,
        "BEGIN RAISE_APPLICATION_ERROR(-20001, 'unhandled'); END;",
        &[],
    )
    .err()
    .unwrap();
    assert_eq!(trixdb_sql::oracle::code(&err), 20001);
    assert!(err.to_string().contains("unhandled"));
}

#[test]
fn staged_dbms_metadata_get_ddl_and_refcursor_and_txn_control() {
    let mut session = fixture();
    session
        .execute(
            "CREATE TABLE ddl_probe (id NUMBER PRIMARY KEY, label VARCHAR2(20))",
            &[],
        )
        .unwrap();

    let (out, _) = run_staged(
        &mut session,
        "DECLARE ddl1 VARCHAR2(4000); ddl2 VARCHAR2(4000); BEGIN ddl1 := DBMS_METADATA.GET_DDL('TABLE', 'DDL_PROBE'); ddl2 := DBMS_METADATA.GET_DDL('TABLE', 'DDL_PROBE', 'DEFAULT'); :1 := ddl1; :2 := ddl2; END;",
        &[Value::Null, Value::Null],
    )
    .unwrap();
    let VarValue::Scalar(Value::Varchar(ddl1)) = &out[0].value else {
        panic!("expected DDL string 1");
    };
    let VarValue::Scalar(Value::Varchar(ddl2)) = &out[1].value else {
        panic!("expected DDL string 2");
    };
    assert!(ddl1.to_uppercase().contains("\"DEFAULT\".\"DDL_PROBE\""));
    assert!(ddl2.to_uppercase().contains("\"DEFAULT\".\"DDL_PROBE\""));

    // SYS_REFCURSOR out-bind
    let (mut out_rc, _) = run_staged(
        &mut session,
        "DECLARE in_team NUMBER := :1; rc SYS_REFCURSOR; BEGIN OPEN rc FOR SELECT name FROM people WHERE team_id = in_team ORDER BY id; :2 := rc; END;",
        &[Value::Int64(1), Value::Null],
    )
    .unwrap();
    let VarValue::Cursor(mut cursor) = out_rc.remove(0).value else {
        panic!("expected cursor");
    };
    let mut rows = Vec::new();
    while let Some(row) = cursor.next_row().unwrap() {
        rows.push(row);
    }
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].values[0], Value::Varchar("Ada".into()));
    assert_eq!(rows[1].values[0], Value::Varchar("Grace".into()));

    // Savepoint & Rollback inside PL/SQL block
    session.execute("CREATE TABLE plq_sp (v INT)", &[]).unwrap();
    run_staged(
        &mut session,
        "BEGIN INSERT INTO plq_sp VALUES (1); SAVEPOINT s1; INSERT INTO plq_sp VALUES (2); ROLLBACK TO SAVEPOINT s1; END;",
        &[],
    )
    .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT COUNT(*) FROM plq_sp"),
        Value::Int64(1)
    );
}

#[test]
fn staged_cursor_attributes_sql_rowcount_and_labeled_loops() {
    let mut session = fixture();
    let (out, _) = run_staged(
        &mut session,
        "DECLARE
            CURSOR c IS SELECT id FROM people ORDER BY id;
            v INT;
            r1 BOOLEAN;
            r2 INT;
            r3 BOOLEAN;
            sum_lbl INT := 0;
        BEGIN
            OPEN c;
            FETCH c INTO v;
            r1 := c%FOUND;
            r2 := c%ROWCOUNT;
            CLOSE c;
            r3 := c%ISOPEN;
            <<outer>>
            FOR i IN REVERSE 1..4 LOOP
                FOR j IN 1..3 LOOP
                    IF j = 2 THEN CONTINUE; END IF;
                    sum_lbl := sum_lbl + i * 10 + j;
                    IF i = 3 AND j = 3 THEN EXIT outer; END IF;
                END LOOP;
            END LOOP outer;
            :1 := CASE WHEN r1 THEN 1 ELSE 0 END;
            :2 := r2;
            :3 := CASE WHEN r3 THEN 1 ELSE 0 END;
            :4 := sum_lbl;
        END;",
        &[Value::Null, Value::Null, Value::Null, Value::Null],
    )
    .unwrap();
    assert!(matches!(out[0].value, VarValue::Scalar(Value::Int64(1))));
    assert!(matches!(out[1].value, VarValue::Scalar(Value::Int64(1))));
    assert!(matches!(out[2].value, VarValue::Scalar(Value::Int64(0))));
    // i=4: j=1 -> 41, j=3 -> 43; i=3: j=1 -> 31, j=3 -> 33 then exit outer. Total = 148
    assert!(matches!(out[3].value, VarValue::Scalar(Value::Int64(148))));

    // SQL%ROWCOUNT + EXECUTE IMMEDIATE INTO USING
    let (out_sql, _) = run_staged(
        &mut session,
        "DECLARE cnt NUMBER; rc NUMBER;
        BEGIN
            UPDATE people SET team_id = 1 WHERE id <= 2;
            rc := SQL%ROWCOUNT;
            EXECUTE IMMEDIATE 'SELECT COUNT(*) FROM people WHERE team_id = :1' INTO cnt USING 1;
            :1 := rc;
            :2 := cnt;
        END;",
        &[Value::Null, Value::Null],
    )
    .unwrap();
    assert!(matches!(
        out_sql[0].value,
        VarValue::Scalar(Value::Int64(2))
    ));
    assert!(matches!(
        out_sql[1].value,
        VarValue::Scalar(Value::Int64(2))
    ));
}

#[test]
fn staged_zero_divide_reraise_dbms_lob_stats_and_compile_errors() {
    let mut session = fixture();
    let (out, _) = run_staged(
        &mut session,
        "DECLARE
            a NUMBER := 10;
            b NUMBER := 0;
            res VARCHAR2(50);
            l1 INT;
            l2 VARCHAR2(20);
            l3 INT;
        BEGIN
            DBMS_STATS.GATHER_TABLE_STATS('DEFAULT', 'PEOPLE');
            l1 := DBMS_LOB.GETLENGTH(TO_CLOB('hello world'));
            l2 := DBMS_LOB.SUBSTR(TO_CLOB('abcdefgh'), 3, 2);
            l3 := DBMS_LOB.INSTR(TO_CLOB('abcdeabcde'), 'cd', 4);
            BEGIN
                a := a / b;
            EXCEPTION
                WHEN ZERO_DIVIDE THEN RAISE;
            END;
        EXCEPTION
            WHEN ZERO_DIVIDE THEN
                res := 'div0:' || SQLCODE;
                :1 := res;
                :2 := l1;
                :3 := l2;
                :4 := l3;
        END;",
        &[Value::Null, Value::Null, Value::Null, Value::Null],
    )
    .unwrap();
    assert!(matches!(&out[0].value, VarValue::Scalar(Value::Varchar(s)) if s == "div0:-1476"));
    assert!(matches!(out[1].value, VarValue::Scalar(Value::Int64(11))));
    assert!(matches!(&out[2].value, VarValue::Scalar(Value::Varchar(s)) if s == "bcd"));
    assert!(matches!(out[3].value, VarValue::Scalar(Value::Int64(8))));

    // Undeclared variable must fail with ORA-06550 PlsqlCompile even inside WHEN OTHERS
    let err = run_staged(
        &mut session,
        "BEGIN ghost := 1; EXCEPTION WHEN OTHERS THEN NULL; END;",
        &[],
    )
    .err()
    .unwrap();
    assert!(matches!(err, DbError::PlsqlCompile(_)));
    assert_eq!(trixdb_sql::oracle::code(&err), 6550);
}

#[test]
fn compound_trigger_runs_timing_sections_with_one_frame() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE ct_cmp_t (id NUMBER)",
        "CREATE TABLE ct_cmp_log (tag VARCHAR2(30), n NUMBER)",
        "CREATE OR REPLACE TRIGGER ct_cmp_tr FOR INSERT ON ct_cmp_t COMPOUND TRIGGER \
         n NUMBER := 0; \
         BEFORE STATEMENT IS BEGIN n := n + 1; INSERT INTO ct_cmp_log VALUES ('bs', n); END BEFORE STATEMENT; \
         AFTER EACH ROW IS BEGIN n := n + 1; INSERT INTO ct_cmp_log VALUES ('ar' || :NEW.id, n); END AFTER EACH ROW; \
         AFTER STATEMENT IS BEGIN INSERT INTO ct_cmp_log VALUES ('as', n); END AFTER STATEMENT; \
         END;",
    ] {
        session
            .execute(sql, &[])
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    session
        .execute(
            "INSERT INTO ct_cmp_t SELECT 1 FROM DUAL UNION ALL SELECT 2 FROM DUAL",
            &[],
        )
        .unwrap();
    let Outcome::Rows(cursor) = session
        .execute("SELECT tag, n FROM ct_cmp_log ORDER BY tag", &[])
        .unwrap()
        .outcome
    else {
        panic!("expected rows");
    };
    let rows: Vec<Vec<Value>> = cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect();
    assert_eq!(
        rows,
        vec![
            vec![Value::Varchar("ar1".into()), Value::Int64(2)],
            vec![Value::Varchar("ar2".into()), Value::Int64(3)],
            vec![Value::Varchar("as".into()), Value::Int64(3)],
            vec![Value::Varchar("bs".into()), Value::Int64(1)],
        ]
    );
    // A second statement starts a fresh compound-trigger frame.
    session
        .execute("INSERT INTO ct_cmp_t VALUES (3)", &[])
        .unwrap();
    assert_eq!(
        query_single_scalar(
            &mut session,
            "SELECT MAX(n) FROM ct_cmp_log WHERE tag = 'bs'"
        ),
        Value::Int64(1)
    );
    assert_eq!(
        query_single_scalar(&mut session, "SELECT n FROM ct_cmp_log WHERE tag = 'ar3'"),
        Value::Int64(2)
    );
    assert_eq!(
        query_single_scalar(
            &mut session,
            "SELECT trigger_type FROM user_triggers WHERE trigger_name = 'CT_CMP_TR'"
        ),
        Value::Varchar("COMPOUND".into())
    );
}

#[test]
fn statement_trigger_may_read_its_own_table() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE sr_t (id NUMBER)",
        "CREATE TABLE sr_log (n NUMBER)",
        "INSERT INTO sr_t VALUES (1)",
        "CREATE OR REPLACE TRIGGER sr_tr BEFORE INSERT ON sr_t BEGIN \
         INSERT INTO sr_log SELECT COUNT(*) FROM sr_t; END;",
    ] {
        session
            .execute(sql, &[])
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    session.execute("INSERT INTO sr_t VALUES (2)", &[]).unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT n FROM sr_log"),
        Value::Int64(1)
    );
}

#[test]
fn package_variables_hold_session_state_and_reset() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE OR REPLACE PACKAGE pk_state AS g NUMBER := 7; \
         FUNCTION get_value RETURN NUMBER; PROCEDURE set_value(v NUMBER); END;",
        "CREATE OR REPLACE PACKAGE BODY pk_state AS \
         FUNCTION get_value RETURN NUMBER IS BEGIN RETURN g; END; \
         PROCEDURE set_value(v NUMBER) IS BEGIN g := v; END; \
         END;",
    ] {
        session
            .execute(sql, &[])
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    assert_eq!(
        query_single_scalar(&mut session, "SELECT pk_state.get_value() FROM DUAL"),
        Value::Int64(7)
    );
    session
        .execute("BEGIN pk_state.set_value(42); END;", &[])
        .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT pk_state.get_value() FROM DUAL"),
        Value::Int64(42)
    );
    session.reset().unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT pk_state.get_value() FROM DUAL"),
        Value::Int64(7)
    );
}

#[test]
fn package_initialization_runs_once_per_session_instantiation() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE OR REPLACE PACKAGE pk_init AS \
         FUNCTION get_value RETURN NUMBER; PROCEDURE set_value(v NUMBER); END;",
        "CREATE OR REPLACE PACKAGE BODY pk_init AS \
         g NUMBER; \
         FUNCTION get_value RETURN NUMBER IS BEGIN RETURN g; END; \
         PROCEDURE set_value(v NUMBER) IS BEGIN g := v; END; \
         BEGIN g := 3; \
         END;",
    ] {
        session
            .execute(sql, &[])
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    assert_eq!(
        query_single_scalar(&mut session, "SELECT pk_init.get_value() FROM DUAL"),
        Value::Int64(3)
    );
    session
        .execute("BEGIN pk_init.set_value(8); END;", &[])
        .unwrap();
    assert_eq!(
        query_single_scalar(&mut session, "SELECT pk_init.get_value() FROM DUAL"),
        Value::Int64(8)
    );
}

#[test]
fn plsql_collections_forall_and_bulk_collect() {
    let mut session = fixture();
    session
        .execute("CREATE TABLE ct_forall (v NUMBER)", &[])
        .unwrap();
    run_staged(
        &mut session,
        "DECLARE TYPE numtab IS TABLE OF NUMBER; l numtab := numtab(1, 2, 3); BEGIN \
         FORALL i IN 1..l.COUNT INSERT INTO ct_forall VALUES (l(i)); END;",
        &[],
    )
    .unwrap();
    let Outcome::Rows(cursor) = session
        .execute("SELECT v FROM ct_forall ORDER BY v", &[])
        .unwrap()
        .outcome
    else {
        panic!("rows");
    };
    let rows: Vec<Value> = cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values[0].clone())
        .collect();
    assert_eq!(
        rows,
        vec![Value::Int64(1), Value::Int64(2), Value::Int64(3)]
    );

    session
        .execute("CREATE TABLE ct_bulk_t (v NUMBER)", &[])
        .unwrap();
    session
        .execute(
            "CREATE TABLE ct_bulk_out (n NUMBER, first NUMBER, last NUMBER)",
            &[],
        )
        .unwrap();
    for v in [10, 20, 30] {
        session
            .execute(&format!("INSERT INTO ct_bulk_t VALUES ({v})"), &[])
            .unwrap();
    }
    run_staged(
        &mut session,
        "DECLARE TYPE numtab IS TABLE OF NUMBER; l numtab; n NUMBER; f NUMBER; z NUMBER; BEGIN \
         SELECT v BULK COLLECT INTO l FROM ct_bulk_t ORDER BY v; \
         n := l.COUNT; f := l(1); z := l(l.COUNT); \
         INSERT INTO ct_bulk_out VALUES (n, f, z); END;",
        &[],
    )
    .unwrap();
    let Outcome::Rows(cursor) = session
        .execute("SELECT n, first, last FROM ct_bulk_out", &[])
        .unwrap()
        .outcome
    else {
        panic!("rows");
    };
    let rows: Vec<Vec<Value>> = cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect();
    assert_eq!(
        rows,
        vec![vec![Value::Int64(3), Value::Int64(10), Value::Int64(30)]]
    );

    // Oracle rejects a collection attribute directly inside SQL; the
    // statement is a PL/SQL compilation error.
    let err = match run_staged(
        &mut session,
        "DECLARE TYPE numtab IS TABLE OF NUMBER; l numtab; BEGIN \
         SELECT v BULK COLLECT INTO l FROM ct_bulk_t; \
         INSERT INTO ct_bulk_out VALUES (l.COUNT, 0, 0); END;",
        &[],
    ) {
        Err(error) => error,
        Ok(_) => panic!("collection attribute inside SQL must fail"),
    };
    assert_eq!(trixdb_sql::oracle::code(&err), 6550, "{err}");

    let (out, _) = run_staged(
        &mut session,
        "DECLARE TYPE numtab IS TABLE OF NUMBER; l numtab := numtab(1, 2, 3); \
         s NUMBER := 0; BEGIN \
         l.EXTEND; l(4) := 4; l.DELETE(3); \
         s := l(1) + l(2) + l(4); \
         :1 := s; :2 := l.COUNT; END;",
        &[Value::Null, Value::Null],
    )
    .unwrap();
    assert!(matches!(&out[0].value, VarValue::Scalar(Value::Int64(7))));
    assert!(matches!(&out[1].value, VarValue::Scalar(Value::Int64(3))));
}

#[test]
fn user_defined_type_catalog_rows_follow_create_and_drop() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE OR REPLACE TYPE probe_obj AS OBJECT (x NUMBER)", &[])
        .unwrap();
    session
        .execute("CREATE OR REPLACE TYPE probe_tab AS TABLE OF NUMBER", &[])
        .unwrap();
    assert_eq!(
        query_single_scalar(
            &mut session,
            "SELECT COUNT(*) FROM user_types WHERE type_name = 'PROBE_OBJ'"
        ),
        Value::Int64(1)
    );
    assert_eq!(
        query_single_scalar(
            &mut session,
            "SELECT typecode FROM user_types WHERE type_name = 'PROBE_TAB'"
        ),
        Value::Varchar("COLLECTION".into())
    );
    assert_eq!(
        query_single_scalar(
            &mut session,
            "SELECT attributes FROM user_types WHERE type_name = 'PROBE_OBJ'"
        ),
        Value::Int64(1)
    );
    assert_eq!(
        query_single_scalar(
            &mut session,
            "SELECT COUNT(*) FROM all_types WHERE owner = USER AND type_name IN ('PROBE_OBJ', 'PROBE_TAB')"
        ),
        Value::Int64(2)
    );
    assert_eq!(
        query_single_scalar(
            &mut session,
            "SELECT object_type FROM user_objects WHERE object_name = 'PROBE_OBJ'"
        ),
        Value::Varchar("TYPE".into())
    );
    session.execute("DROP TYPE probe_obj", &[]).unwrap();
    assert_eq!(
        query_single_scalar(
            &mut session,
            "SELECT COUNT(*) FROM user_types WHERE type_name = 'PROBE_OBJ'"
        ),
        Value::Int64(0)
    );
}

use trixdb_sql::EngineExt as _;

#[test]
fn a_block_that_ran_ddl_inside_a_transaction_succeeds() {
    let engine = trixdb_sql::Engine::in_memory().unwrap();
    let mut session = engine.session(trixdb_sql::SessionConfig::oracle());
    session
        .execute("CREATE TABLE kept (id NUMBER)", &[])
        .unwrap();
    session.execute("INSERT INTO kept VALUES (1)", &[]).unwrap();
    let block = "BEGIN EXECUTE IMMEDIATE 'CREATE TABLE made (id NUMBER)'; \
                 EXECUTE IMMEDIATE 'INSERT INTO made VALUES (2)'; END;";
    session.execute(block, &[]).unwrap();
    // The DDL committed what came before it, and what came after is open.
    session.rollback().unwrap();
    let mut count = |table: &str| {
        let rows = session
            .query(&format!("SELECT COUNT(*) FROM {table}"), &[])
            .unwrap();
        rows.into_rows().unwrap()[0].values[0].as_i64_lossless()
    };
    assert_eq!((count("kept"), count("made")), (Some(1), Some(0)));
}

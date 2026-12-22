//! Oracle data dictionary acceptance: the catalog-backed relations resolve
//! through the ordinary SQL layer (projection, filtering, joins, SYS
//! qualification) and report real catalog state Ã¢â‚¬â€ never invented rows.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::{Engine, Outcome, SessionConfig};

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .outcome
    else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn fixture() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE items(id INTEGER PRIMARY KEY, name VARCHAR2(30) NOT NULL, v INTEGER)",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE INDEX items_v_ix ON items(v DESC)", &[])
        .unwrap();
    session
        .execute("CREATE SEQUENCE seq_t START WITH 10 INCREMENT BY 5", &[])
        .unwrap();
    session.commit().unwrap();
    (engine, session)
}

fn varchar(value: &Value) -> &str {
    let Value::Varchar(text) = value else {
        panic!("expected varchar, got {value:?}");
    };
    text
}

#[test]
fn all_users_contains_session_user_with_stable_id() {
    let (_engine, mut session) = fixture();
    let result = rows(&mut session, "SELECT USERNAME, USER_ID FROM ALL_USERS");
    assert!(!result.is_empty());
    let schema = session_schema(&mut session);
    assert!(
        result.iter().any(|row| varchar(&row[0]) == schema),
        "session user {schema} missing from ALL_USERS: {result:?}"
    );
    // Sorted-ordinal ids: unique and positive.
    let mut ids: Vec<i64> = result
        .iter()
        .map(|row| match row[1] {
            Value::Int64(id) => id,
            ref other => panic!("USER_ID not int: {other:?}"),
        })
        .collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), result.len());
    assert!(ids[0] >= 1);
}

fn session_schema(session: &mut trixdb_sql::Session) -> String {
    // The test fixture's session user: derive from USER_USERS, which always
    // reflects exactly the connected session user.
    let result = rows(session, "SELECT USERNAME FROM USER_USERS");
    assert_eq!(result.len(), 1, "USER_USERS must have exactly one row");
    varchar(&result[0][0]).to_string()
}

#[test]
fn user_users_single_open_row() {
    let (_engine, mut session) = fixture();
    let result = rows(
        &mut session,
        "SELECT USERNAME, ACCOUNT_STATUS, CREATED FROM USER_USERS",
    );
    assert_eq!(result.len(), 1);
    assert_eq!(varchar(&result[0][1]), "OPEN");
    // CREATED is honestly NULL: no user-creation timestamp infrastructure.
    assert!(matches!(result[0][2], Value::Null));
}

#[test]
fn all_objects_reports_real_catalog_objects() {
    let (_engine, mut session) = fixture();
    let result = rows(
        &mut session,
        "SELECT OBJECT_NAME, OBJECT_TYPE, STATUS FROM ALL_OBJECTS WHERE OBJECT_TYPE = 'TABLE'",
    );
    assert!(
        result
            .iter()
            .any(|row| varchar(&row[0]) == "ITEMS" && varchar(&row[2]) == "VALID"),
        "ITEMS missing or not VALID: {result:?}"
    );
    // Object ids are real, distinct catalog ids.
    let ids = rows(
        &mut session,
        "SELECT DISTINCT OBJECT_ID FROM ALL_OBJECTS ORDER BY OBJECT_ID",
    );
    assert!(ids.len() >= 3, "table + indexes + sequence: {ids:?}");
}

#[test]
fn all_objects_joins_with_all_tables_through_normal_planner() {
    let (_engine, mut session) = fixture();
    let result = rows(
        &mut session,
        "SELECT o.OBJECT_TYPE FROM ALL_OBJECTS o JOIN ALL_TABLES t \
         ON o.OBJECT_NAME = t.TABLE_NAME WHERE o.OBJECT_NAME = 'ITEMS'",
    );
    assert_eq!(
        result.len(),
        1,
        "join must produce exactly one row: {result:?}"
    );
    assert_eq!(varchar(&result[0][0]), "TABLE");
}

#[test]
fn sys_qualified_dictionary_resolves() {
    let (_engine, mut session) = fixture();
    let result = rows(
        &mut session,
        "SELECT OBJECT_NAME FROM SYS.ALL_OBJECTS WHERE OBJECT_NAME = 'ITEMS' AND OBJECT_TYPE = 'TABLE'",
    );
    assert_eq!(result.len(), 1);
}

#[test]
fn all_sequences_reflects_real_definition() {
    let (_engine, mut session) = fixture();
    let result = rows(
        &mut session,
        "SELECT SEQUENCE_NAME, INCREMENT_BY, MIN_VALUE, CYCLE_FLAG, LAST_NUMBER \
         FROM ALL_SEQUENCES WHERE SEQUENCE_NAME = 'SEQ_T'",
    );
    assert_eq!(result.len(), 1, "SEQ_T missing: {result:?}");
    let row = &result[0];
    assert!(matches!(row[1], Value::Int64(5)));
    // LAST_NUMBER is runtime state, honestly NULL until the sequence store
    // is wired into the dictionary (documented limitation).
    assert!(matches!(row[4], Value::Null));
}

#[test]
fn all_ind_columns_positions_and_direction() {
    let (_engine, mut session) = fixture();
    let result = rows(
        &mut session,
        "SELECT INDEX_NAME, COLUMN_NAME, COLUMN_POSITION, DESCEND FROM ALL_IND_COLUMNS \
         WHERE TABLE_NAME = 'ITEMS' AND INDEX_NAME = 'ITEMS_V_IX'",
    );
    assert_eq!(result.len(), 1, "expected one index column: {result:?}");
    assert_eq!(varchar(&result[0][1]), "V");
    assert!(matches!(result[0][2], Value::Int64(1)));
    assert_eq!(varchar(&result[0][3]), "DESC");
}

#[test]
fn ind_columns_char_length_only_for_character_types() {
    let (_engine, mut session) = fixture();
    let result = rows(
        &mut session,
        "SELECT COLUMN_NAME, CHAR_LENGTH FROM USER_IND_COLUMNS WHERE TABLE_NAME = 'ITEMS'",
    );
    assert!(!result.is_empty());
    for row in &result {
        let Value::Int64(len) = row[1] else {
            panic!("CHAR_LENGTH not int: {row:?}");
        };
        if varchar(&row[0]) == "V" {
            assert_eq!(len, 0, "INTEGER column must have CHAR_LENGTH 0");
        }
    }
}

#[test]
fn constraints_expose_primary_key_with_positions() {
    let (_engine, mut session) = fixture();
    // Mirrors the ojdbc getPrimaryKeys query shape (frame-32 capture):
    // comma join of all_cons_columns/all_constraints on owner+table+name.
    let result = rows(
        &mut session,
        "SELECT c.column_name, c.position, c.constraint_name          FROM all_cons_columns c, all_constraints k          WHERE k.constraint_type = 'P'            AND k.table_name = 'ITEMS'            AND k.constraint_name = c.constraint_name            AND k.table_name = c.table_name            AND k.owner = c.owner          ORDER BY column_name",
    );
    assert_eq!(result.len(), 1, "ITEMS has one PK column: {result:?}");
    assert_eq!(varchar(&result[0][0]), "ID");
    assert!(matches!(result[0][1], Value::Int64(1)));
    assert_eq!(varchar(&result[0][2]), "SYS_C1_PK");
}

#[test]
fn constraints_report_real_generated_and_user_names() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE cons_t(id INTEGER PRIMARY KEY, email VARCHAR2(40) CONSTRAINT uq_email UNIQUE)",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    let result = rows(
        &mut session,
        "SELECT CONSTRAINT_NAME, CONSTRAINT_TYPE, STATUS, GENERATED FROM USER_CONSTRAINTS          WHERE TABLE_NAME = 'CONS_T' ORDER BY CONSTRAINT_TYPE",
    );
    assert_eq!(result.len(), 2, "P + U constraints: {result:?}");
    let (pk, uq) = if varchar(&result[0][1]) == "P" {
        (&result[0], &result[1])
    } else {
        (&result[1], &result[0])
    };
    assert_eq!(varchar(&pk[2]), "ENABLED");
    assert_eq!(varchar(&pk[3]), "GENERATED NAME");
    assert_eq!(varchar(&uq[0]), "UQ_EMAIL");
    assert_eq!(varchar(&uq[3]), "USER NAME");
    assert_eq!(varchar(&uq[1]), "U");
    // NOT DEFERRABLE / VALIDATED reflect the only engine behavior.
    let deferrable = rows(
        &mut session,
        "SELECT DEFERRABLE, VALIDATED FROM USER_CONSTRAINTS WHERE CONSTRAINT_NAME = 'UQ_EMAIL'",
    );
    assert_eq!(varchar(&deferrable[0][0]), "NOT DEFERRABLE");
    assert_eq!(varchar(&deferrable[0][1]), "VALIDATED");
}

#[test]
fn constraints_cover_check_not_null_and_foreign_key_with_columns() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE depts (\
             dept_id NUMBER(6) CONSTRAINT pk_depts PRIMARY KEY, \
             code VARCHAR2(12) CONSTRAINT uq_dept_code UNIQUE, \
             budget NUMBER(12, 2) NOT NULL)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE emps (\
             emp_id NUMBER(8) CONSTRAINT pk_emps PRIMARY KEY, \
             dept_id NUMBER(6), \
             email VARCHAR2(60) NOT NULL, \
             salary NUMBER(10, 2) CONSTRAINT chk_emp_sal CHECK (salary > 0), \
             CONSTRAINT fk_emp_dept FOREIGN KEY (dept_id) REFERENCES depts(dept_id) ON DELETE CASCADE)",
            &[],
        )
        .unwrap();
    session.commit().unwrap();

    // DEPTS has: PK_DEPTS (P), UQ_DEPT_CODE (U), and generated NOT NULL on BUDGET (C),
    // never a separate NOT NULL row for the PK column.
    let depts_cons = rows(
        &mut session,
        "SELECT CONSTRAINT_NAME, CONSTRAINT_TYPE, SEARCH_CONDITION, GENERATED, INDEX_NAME \
         FROM USER_CONSTRAINTS WHERE TABLE_NAME = 'DEPTS' ORDER BY CONSTRAINT_TYPE, CONSTRAINT_NAME",
    );
    assert_eq!(depts_cons.len(), 3, "P + U + C(NOT NULL): {depts_cons:?}");
    assert_eq!(varchar(&depts_cons[0][1]), "C");
    assert_eq!(varchar(&depts_cons[0][2]), "\"BUDGET\" IS NOT NULL");
    assert_eq!(varchar(&depts_cons[0][3]), "GENERATED NAME");
    assert!(matches!(depts_cons[0][4], Value::Null));
    assert_eq!(varchar(&depts_cons[1][0]), "PK_DEPTS");
    assert_eq!(varchar(&depts_cons[1][1]), "P");
    assert_eq!(varchar(&depts_cons[1][4]), "PK_DEPTS");
    assert_eq!(varchar(&depts_cons[2][0]), "UQ_DEPT_CODE");
    assert_eq!(varchar(&depts_cons[2][1]), "U");

    // EMPS has: PK_EMPS (P), CHK_EMP_SAL (C), generated NOT NULL on EMAIL (C), FK_EMP_DEPT (R).
    let emps_cons = rows(
        &mut session,
        "SELECT CONSTRAINT_NAME, CONSTRAINT_TYPE, SEARCH_CONDITION, R_OWNER, R_CONSTRAINT_NAME, DELETE_RULE, GENERATED, INDEX_NAME \
         FROM USER_CONSTRAINTS WHERE TABLE_NAME = 'EMPS' ORDER BY CONSTRAINT_TYPE, CONSTRAINT_NAME",
    );
    assert_eq!(emps_cons.len(), 4, "P + 2*C + R: {emps_cons:?}");
    let chk = emps_cons
        .iter()
        .find(|r| varchar(&r[0]) == "CHK_EMP_SAL")
        .expect("CHK_EMP_SAL missing");
    assert_eq!(varchar(&chk[1]), "C");
    assert!(
        varchar(&chk[2]).contains("salary > 0"),
        "check sql: {:?}",
        chk[2]
    );
    assert_eq!(varchar(&chk[6]), "USER NAME");
    assert!(matches!(chk[7], Value::Null));

    let fk = emps_cons
        .iter()
        .find(|r| varchar(&r[0]) == "FK_EMP_DEPT")
        .expect("FK_EMP_DEPT missing");
    assert_eq!(varchar(&fk[1]), "R");
    assert!(matches!(fk[2], Value::Null));
    assert_eq!(varchar(&fk[3]), "DEFAULT");
    assert_eq!(varchar(&fk[4]), "PK_DEPTS");
    assert_eq!(varchar(&fk[5]), "CASCADE");
    assert_eq!(varchar(&fk[6]), "USER NAME");
    assert!(matches!(fk[7], Value::Null));

    // USER_CONS_COLUMNS covers P, U, R (with position=1) and C (position=NULL).
    let cons_cols = rows(
        &mut session,
        "SELECT CONSTRAINT_NAME, COLUMN_NAME, POSITION FROM USER_CONS_COLUMNS \
         WHERE TABLE_NAME = 'EMPS' ORDER BY CONSTRAINT_NAME, COLUMN_NAME",
    );
    let has_col = |cname: &str, col: &str, pos: Option<i64>| {
        cons_cols.iter().any(|r| {
            varchar(&r[0]) == cname
                && varchar(&r[1]) == col
                && match (pos, &r[2]) {
                    (Some(p), Value::Int64(v)) => *v == p,
                    (None, Value::Null) => true,
                    _ => false,
                }
        })
    };
    assert!(has_col("PK_EMPS", "EMP_ID", Some(1)), "{cons_cols:?}");
    assert!(has_col("FK_EMP_DEPT", "DEPT_ID", Some(1)), "{cons_cols:?}");
    assert!(has_col("CHK_EMP_SAL", "SALARY", None), "{cons_cols:?}");
    assert!(
        cons_cols
            .iter()
            .any(|r| varchar(&r[1]) == "EMAIL" && matches!(r[2], Value::Null)),
        "NOT NULL column missing in USER_CONS_COLUMNS: {cons_cols:?}"
    );
}

#[test]
fn privilege_filtering_gates_user_all_and_dba_views() {
    use trixdb_core::DbError;

    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(SessionConfig {
        schema: "SCOTT".into(),
        ..SessionConfig::oracle()
    });
    for sql in [
        "CREATE TABLE emp (id NUMBER(10) PRIMARY KEY, sal NUMBER(10, 2))",
        "CREATE INDEX emp_sal_ix ON emp (sal)",
        "CREATE VIEW emp_v AS SELECT id, sal FROM emp",
        "CREATE SEQUENCE emp_seq START WITH 1",
        "CREATE USER bob IDENTIFIED BY secret",
        "GRANT CREATE SESSION, CREATE TABLE TO bob",
        "CREATE USER carol IDENTIFIED BY secret",
        "GRANT CREATE SESSION TO carol",
        "CREATE ROLE readers",
    ] {
        admin.execute(sql, &[]).unwrap();
    }

    let mut bob = crate::support::login_as(
        &engine,
        "BOB",
        "secret",
        SessionConfig {
            schema: "BOB".into(),
            ..SessionConfig::oracle()
        },
    )
    .unwrap();
    bob.execute("CREATE TABLE bob_own (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    bob.commit().unwrap();

    // USER_* sees only BOB's objects.
    let user_tabs = rows(&mut bob, "SELECT TABLE_NAME FROM USER_TABLES");
    assert_eq!(user_tabs, vec![vec![Value::Varchar("BOB_OWN".into())]]);
    let user_u = rows(&mut bob, "SELECT USERNAME FROM USER_USERS");
    assert_eq!(user_u, vec![vec![Value::Varchar("BOB".into())]]);

    // ALL_* hides SCOTT's ungranted objects from BOB.
    let all_tabs = rows(&mut bob, "SELECT OWNER, TABLE_NAME FROM ALL_TABLES");
    assert_eq!(
        all_tabs,
        vec![vec![
            Value::Varchar("BOB".into()),
            Value::Varchar("BOB_OWN".into())
        ]]
    );
    let all_views = rows(&mut bob, "SELECT VIEW_NAME FROM ALL_VIEWS");
    assert!(all_views.is_empty(), "ungranted view hidden: {all_views:?}");
    let all_seqs = rows(&mut bob, "SELECT SEQUENCE_NAME FROM ALL_SEQUENCES");
    assert!(all_seqs.is_empty(), "ungranted seq hidden: {all_seqs:?}");
    let all_objs = rows(&mut bob, "SELECT OBJECT_NAME FROM ALL_OBJECTS");
    assert!(
        all_objs
            .iter()
            .all(|r| varchar(&r[0]).starts_with("BOB_OWN") || varchar(&r[0]).starts_with("SYS_C")),
        "ungranted SCOTT objects leaked into ALL_OBJECTS: {all_objs:?}"
    );
    let all_cons = rows(&mut bob, "SELECT TABLE_NAME FROM ALL_CONSTRAINTS");
    assert!(
        all_cons.iter().all(|r| varchar(&r[0]) == "BOB_OWN"),
        "ungranted constraints leaked: {all_cons:?}"
    );

    // DBA_* is rejected with ORA-01031 (InsufficientPrivileges) for non-DBA users.
    for dba_sql in [
        "SELECT TABLE_NAME FROM DBA_TABLES",
        "SELECT VIEW_NAME FROM DBA_VIEWS",
        "SELECT OBJECT_NAME FROM DBA_OBJECTS",
        "SELECT COLUMN_NAME FROM DBA_TAB_COLUMNS",
        "SELECT CONSTRAINT_NAME FROM DBA_CONSTRAINTS",
        "SELECT USERNAME FROM DBA_USERS",
    ] {
        let err = bob.execute(dba_sql, &[]).unwrap_err();
        assert!(
            matches!(err, DbError::InsufficientPrivileges(_)),
            "{dba_sql} must raise InsufficientPrivileges, got {err:?}"
        );
        assert_eq!(trixdb_sql::oracle::code(&err), 1031);
    }

    // Grant direct SELECT on emp, PUBLIC SELECT on emp_v, and role SELECT on emp_seq.
    for sql in [
        "GRANT SELECT ON emp TO bob",
        "GRANT SELECT ON emp_v TO PUBLIC",
        "GRANT SELECT ON emp_seq TO readers",
        "GRANT readers TO bob",
    ] {
        admin.execute(sql, &[]).unwrap();
    }
    bob.commit().unwrap();

    let all_tabs = rows(
        &mut bob,
        "SELECT OWNER, TABLE_NAME FROM ALL_TABLES ORDER BY OWNER, TABLE_NAME",
    );
    assert_eq!(
        all_tabs,
        vec![
            vec![
                Value::Varchar("BOB".into()),
                Value::Varchar("BOB_OWN".into())
            ],
            vec![Value::Varchar("SCOTT".into()), Value::Varchar("EMP".into())],
        ]
    );
    let all_views = rows(&mut bob, "SELECT OWNER, VIEW_NAME FROM ALL_VIEWS");
    assert_eq!(
        all_views,
        vec![vec![
            Value::Varchar("SCOTT".into()),
            Value::Varchar("EMP_V".into())
        ]]
    );
    let all_seqs = rows(
        &mut bob,
        "SELECT SEQUENCE_OWNER, SEQUENCE_NAME FROM ALL_SEQUENCES",
    );
    assert_eq!(
        all_seqs,
        vec![vec![
            Value::Varchar("SCOTT".into()),
            Value::Varchar("EMP_SEQ".into())
        ]]
    );
    let all_tab_cols = rows(
        &mut bob,
        "SELECT TABLE_NAME, COLUMN_NAME FROM ALL_TAB_COLUMNS WHERE OWNER = 'SCOTT' ORDER BY TABLE_NAME, COLUMN_ID",
    );
    assert_eq!(all_tab_cols.len(), 4, "EMP(2) + EMP_V(2): {all_tab_cols:?}");

    // ALL_TAB_PRIVS exposes the real grants visible to BOB.
    let privs = rows(
        &mut bob,
        "SELECT GRANTEE, TABLE_NAME, PRIVILEGE FROM ALL_TAB_PRIVS ORDER BY TABLE_NAME",
    );
    assert_eq!(
        privs,
        vec![
            vec![
                Value::Varchar("BOB".into()),
                Value::Varchar("EMP".into()),
                Value::Varchar("SELECT".into())
            ],
            vec![
                Value::Varchar("READERS".into()),
                Value::Varchar("EMP_SEQ".into()),
                Value::Varchar("SELECT".into())
            ],
            vec![
                Value::Varchar("PUBLIC".into()),
                Value::Varchar("EMP_V".into()),
                Value::Varchar("SELECT".into())
            ],
        ]
    );

    // ALTER SESSION SET CURRENT_SCHEMA changes resolution, NOT USER_* ownership.
    bob.execute("ALTER SESSION SET CURRENT_SCHEMA = scott", &[])
        .unwrap();
    let user_tabs_after = rows(&mut bob, "SELECT TABLE_NAME FROM USER_TABLES");
    assert_eq!(
        user_tabs_after,
        vec![vec![Value::Varchar("BOB_OWN".into())]]
    );
    let user_u_after = rows(&mut bob, "SELECT USERNAME FROM USER_USERS");
    assert_eq!(user_u_after, vec![vec![Value::Varchar("BOB".into())]]);

    // Revoking removes visibility from ALL_*.
    admin.execute("REVOKE SELECT ON emp FROM bob", &[]).unwrap();
    admin
        .execute("REVOKE SELECT ON emp_v FROM PUBLIC", &[])
        .unwrap();
    bob.commit().unwrap();
    let all_tabs_after = rows(&mut bob, "SELECT TABLE_NAME FROM ALL_TABLES");
    assert_eq!(all_tabs_after, vec![vec![Value::Varchar("BOB_OWN".into())]]);
    assert!(rows(&mut bob, "SELECT VIEW_NAME FROM ALL_VIEWS").is_empty());

    // Granting DBA unlocks DBA_* across all schemas.
    admin.execute("GRANT DBA TO bob", &[]).unwrap();
    bob.commit().unwrap();
    let dba_tabs = rows(
        &mut bob,
        "SELECT OWNER, TABLE_NAME FROM DBA_TABLES ORDER BY OWNER, TABLE_NAME",
    );
    assert_eq!(dba_tabs.len(), 2, "DBA sees BOB_OWN + EMP: {dba_tabs:?}");
    let dba_users = rows(
        &mut bob,
        "SELECT USERNAME, ACCOUNT_STATUS FROM DBA_USERS ORDER BY USERNAME",
    );
    assert!(
        dba_users
            .iter()
            .any(|r| varchar(&r[0]) == "CAROL" && varchar(&r[1]) == "OPEN"),
        "DBA_USERS must list CAROL: {dba_users:?}"
    );
    // Unrestricted embedded owner can also query DBA_* directly.
    let admin_dba = rows(
        &mut admin,
        "SELECT TABLE_NAME FROM DBA_TABLES ORDER BY TABLE_NAME",
    );
    assert_eq!(admin_dba.len(), 2);
}

#[test]
fn v_dollar_views_and_view_column_metadata_are_accurate() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig {
        schema: "SIM".into(),
        ..SessionConfig::oracle()
    });
    session
        .execute(
            "CREATE TABLE v_src (id NUMBER(10) PRIMARY KEY, amt NUMBER(12, 2), dt DATE)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE VIEW v_compat AS SELECT id, CAST(amt AS NUMBER(12, 2)) AS total_amt, dt FROM v_src",
            &[],
        )
        .unwrap();
    session.commit().unwrap();

    // View columns in USER_TAB_COLUMNS / ALL_TAB_COLUMNS carry exact NUMBER precision/scale and DATE length.
    let cols = rows(
        &mut session,
        "SELECT COLUMN_NAME, DATA_TYPE, DATA_PRECISION, DATA_SCALE, DATA_LENGTH \
         FROM ALL_TAB_COLUMNS WHERE TABLE_NAME = 'V_COMPAT' ORDER BY COLUMN_ID",
    );
    assert_eq!(cols.len(), 3);
    assert_eq!(varchar(&cols[0][0]), "ID");
    assert_eq!(varchar(&cols[0][1]), "NUMBER");
    assert_eq!(cols[0][2], Value::Int64(10));
    // `NUMBER(10)` is `NUMBER(10,0)`.
    assert_eq!(cols[0][3], Value::Int64(0));
    assert_eq!(varchar(&cols[1][0]), "TOTAL_AMT");
    assert_eq!(varchar(&cols[1][1]), "NUMBER");
    assert_eq!(cols[1][2], Value::Int64(12));
    assert_eq!(cols[1][3], Value::Int64(2));
    assert_eq!(cols[1][4], Value::Int64(22));
    assert_eq!(varchar(&cols[2][0]), "DT");
    assert_eq!(varchar(&cols[2][1]), "DATE");
    assert!(matches!(cols[2][2], Value::Null));
    assert_eq!(cols[2][4], Value::Int64(7));

    // V$VERSION, V$SESSION, V$DATABASE resolve both unqualified and SYS-qualified.
    let ver = rows(&mut session, "SELECT BANNER FROM V$VERSION");
    assert_eq!(ver.len(), 1);
    assert!(!varchar(&ver[0][0]).is_empty());

    let sess = rows(
        &mut session,
        "SELECT USERNAME, SCHEMANAME, STATUS, TYPE FROM SYS.V$SESSION",
    );
    assert_eq!(
        sess,
        vec![vec![
            Value::Varchar("SIM".into()),
            Value::Varchar("SIM".into()),
            Value::Varchar("ACTIVE".into()),
            Value::Varchar("USER".into()),
        ]]
    );

    let db = rows(
        &mut session,
        "SELECT NAME, LOG_MODE, OPEN_MODE, DATABASE_ROLE FROM V$DATABASE",
    );
    assert_eq!(
        db,
        vec![vec![
            Value::Varchar("TRIXDB".into()),
            Value::Varchar("NOARCHIVELOG".into()),
            Value::Varchar("READ WRITE".into()),
            Value::Varchar("PRIMARY".into()),
        ]]
    );
}

#[test]
fn lazy_dictionary_streaming_supports_early_close_on_large_catalog() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for i in 0..50 {
        session
            .execute(
                &format!(
                    "CREATE TABLE lazy_t_{i:02} (id NUMBER PRIMARY KEY, a NUMBER, b VARCHAR2(10))"
                ),
                &[],
            )
            .unwrap();
    }
    session.commit().unwrap();

    // Early close via query() cursor pulling 1 row out of 50 tables / 150 columns.
    let mut cursor = session
        .query("SELECT TABLE_NAME, COLUMN_NAME FROM ALL_TAB_COLUMNS", &[])
        .unwrap();
    let first = cursor.next_row().unwrap();
    assert!(first.is_some());
    drop(cursor);

    let limited = rows(
        &mut session,
        "SELECT TABLE_NAME FROM ALL_TABLES WHERE ROWNUM <= 5 ORDER BY TABLE_NAME",
    );
    assert_eq!(limited.len(), 5);
}

use trixdb_sql::EngineExt as _;

#[test]
fn session_privileges_and_roles_follow_grants() {
    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(SessionConfig {
        schema: "SCOTT".into(),
        ..SessionConfig::oracle()
    });
    for sql in [
        "CREATE USER bob IDENTIFIED BY secret",
        "GRANT CREATE SESSION TO bob",
        "CREATE ROLE readers",
        "GRANT CREATE TABLE TO readers",
        "GRANT readers TO bob",
    ] {
        admin.execute(sql, &[]).unwrap();
    }
    let mut bob = crate::support::login_as(
        &engine,
        "BOB",
        "secret",
        SessionConfig {
            schema: "BOB".into(),
            ..SessionConfig::oracle()
        },
    )
    .unwrap();
    assert_eq!(
        rows(
            &mut bob,
            "SELECT PRIVILEGE FROM SESSION_PRIVS ORDER BY PRIVILEGE"
        ),
        vec![
            vec![Value::Varchar("CREATE SESSION".into())],
            vec![Value::Varchar("CREATE TABLE".into())]
        ]
    );
    assert_eq!(
        rows(&mut bob, "SELECT ROLE FROM SYS.SESSION_ROLES"),
        vec![vec![Value::Varchar("READERS".into())]]
    );
    assert!(
        rows(
            &mut bob,
            "SELECT PRIVILEGE FROM SESSION_PRIVS WHERE PRIVILEGE = 'CREATE USER'"
        )
        .is_empty()
    );
}

#[test]
fn oracle_dictionary_union_accepts_character_literals() {
    let (_engine, mut session) = fixture();
    let result = rows(
        &mut session,
        "SELECT DISTINCT OBJECT_TYPE FROM ALL_OBJECTS WHERE OBJECT_TYPE = 'TABLE' UNION SELECT 'MATERIALIZED VIEW LOG' FROM DUAL",
    );
    assert_eq!(result.len(), 2);
    assert!(result.iter().any(|row| varchar(&row[0]) == "TABLE"));
    assert!(
        result
            .iter()
            .any(|row| varchar(&row[0]) == "MATERIALIZED VIEW LOG")
    );
    assert!(
        session
            .execute(
                "SELECT OBJECT_TYPE FROM ALL_OBJECTS UNION SELECT 1 FROM DUAL",
                &[]
            )
            .is_err()
    );
}

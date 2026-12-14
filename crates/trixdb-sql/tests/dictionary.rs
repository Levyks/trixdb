//! Oracle data dictionary acceptance: the catalog-backed relations resolve
//! through the ordinary SQL layer (projection, filtering, joins, SYS
//! qualification) and report real catalog state — never invented rows.

use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

async fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session
        .execute(sql, &[])
        .await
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

async fn fixture() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE items(id INTEGER PRIMARY KEY, name VARCHAR2(30) NOT NULL, v INTEGER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX items_v_ix ON items(v DESC)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE SEQUENCE seq_t START WITH 10 INCREMENT BY 5", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    (engine, session)
}

fn varchar(value: &Value) -> &str {
    let Value::Varchar(text) = value else {
        panic!("expected varchar, got {value:?}");
    };
    text
}

#[tokio::test]
async fn all_users_contains_session_user_with_stable_id() {
    let (_engine, mut session) = fixture().await;
    let result = rows(&mut session, "SELECT USERNAME, USER_ID FROM ALL_USERS").await;
    assert!(!result.is_empty());
    let schema = session_schema(&mut session).await;
    assert!(
        result
            .iter()
            .any(|row| varchar(&row[0]) == schema),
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

async fn session_schema(session: &mut trixdb_sql::Session) -> String {
    // The test fixture's session user: derive from USER_USERS, which always
    // reflects exactly the connected session user.
    let result = rows(session, "SELECT USERNAME FROM USER_USERS").await;
    assert_eq!(result.len(), 1, "USER_USERS must have exactly one row");
    varchar(&result[0][0]).to_string()
}

#[tokio::test]
async fn user_users_single_open_row() {
    let (_engine, mut session) = fixture().await;
    let result = rows(
        &mut session,
        "SELECT USERNAME, ACCOUNT_STATUS, CREATED FROM USER_USERS",
    )
    .await;
    assert_eq!(result.len(), 1);
    assert_eq!(varchar(&result[0][1]), "OPEN");
    // CREATED is honestly NULL: no user-creation timestamp infrastructure.
    assert!(matches!(result[0][2], Value::Null));
}

#[tokio::test]
async fn all_objects_reports_real_catalog_objects() {
    let (_engine, mut session) = fixture().await;
    let result = rows(
        &mut session,
        "SELECT OBJECT_NAME, OBJECT_TYPE, STATUS FROM ALL_OBJECTS WHERE OBJECT_TYPE = 'TABLE'",
    )
    .await;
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
    )
    .await;
    assert!(ids.len() >= 3, "table + indexes + sequence: {ids:?}");
}

#[tokio::test]
async fn all_objects_joins_with_all_tables_through_normal_planner() {
    let (_engine, mut session) = fixture().await;
    let result = rows(
        &mut session,
        "SELECT o.OBJECT_TYPE FROM ALL_OBJECTS o JOIN ALL_TABLES t \
         ON o.OBJECT_NAME = t.TABLE_NAME WHERE o.OBJECT_NAME = 'ITEMS'",
    )
    .await;
    assert_eq!(result.len(), 1, "join must produce exactly one row: {result:?}");
    assert_eq!(varchar(&result[0][0]), "TABLE");
}

#[tokio::test]
async fn sys_qualified_dictionary_resolves() {
    let (_engine, mut session) = fixture().await;
    let result = rows(
        &mut session,
        "SELECT OBJECT_NAME FROM SYS.ALL_OBJECTS WHERE OBJECT_NAME = 'ITEMS' AND OBJECT_TYPE = 'TABLE'",
    )
    .await;
    assert_eq!(result.len(), 1);
}

#[tokio::test]
async fn all_sequences_reflects_real_definition() {
    let (_engine, mut session) = fixture().await;
    let result = rows(
        &mut session,
        "SELECT SEQUENCE_NAME, INCREMENT_BY, MIN_VALUE, CYCLE_FLAG, LAST_NUMBER \
         FROM ALL_SEQUENCES WHERE SEQUENCE_NAME = 'SEQ_T'",
    )
    .await;
    assert_eq!(result.len(), 1, "SEQ_T missing: {result:?}");
    let row = &result[0];
    assert!(matches!(row[1], Value::Int64(5)));
    // LAST_NUMBER is runtime state, honestly NULL until the sequence store
    // is wired into the dictionary (documented limitation).
    assert!(matches!(row[4], Value::Null));
}

#[tokio::test]
async fn all_ind_columns_positions_and_direction() {
    let (_engine, mut session) = fixture().await;
    let result = rows(
        &mut session,
        "SELECT INDEX_NAME, COLUMN_NAME, COLUMN_POSITION, DESCEND FROM ALL_IND_COLUMNS \
         WHERE TABLE_NAME = 'ITEMS' AND INDEX_NAME = 'ITEMS_V_IX'",
    )
    .await;
    assert_eq!(result.len(), 1, "expected one index column: {result:?}");
    assert_eq!(varchar(&result[0][1]), "V");
    assert!(matches!(result[0][2], Value::Int64(1)));
    assert_eq!(varchar(&result[0][3]), "DESC");
}

#[tokio::test]
async fn ind_columns_char_length_only_for_character_types() {
    let (_engine, mut session) = fixture().await;
    let result = rows(
        &mut session,
        "SELECT COLUMN_NAME, CHAR_LENGTH FROM USER_IND_COLUMNS WHERE TABLE_NAME = 'ITEMS'",
    )
    .await;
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

#[tokio::test]
async fn constraints_expose_primary_key_with_positions() {
    let (_engine, mut session) = fixture().await;
    // Mirrors the ojdbc getPrimaryKeys query shape (frame-32 capture):
    // comma join of all_cons_columns/all_constraints on owner+table+name.
    let result = rows(
        &mut session,
        "SELECT c.column_name, c.position, c.constraint_name          FROM all_cons_columns c, all_constraints k          WHERE k.constraint_type = 'P'            AND k.table_name = 'ITEMS'            AND k.constraint_name = c.constraint_name            AND k.table_name = c.table_name            AND k.owner = c.owner          ORDER BY column_name",
    )
    .await;
    assert_eq!(result.len(), 1, "ITEMS has one PK column: {result:?}");
    assert_eq!(varchar(&result[0][0]), "ID");
    assert!(matches!(result[0][1], Value::Int64(1)));
    assert_eq!(varchar(&result[0][2]), format!("SYS_C1_PK").as_str());
}

#[tokio::test]
async fn constraints_report_real_generated_and_user_names() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE cons_t(id INTEGER PRIMARY KEY, email VARCHAR2(40) CONSTRAINT uq_email UNIQUE)",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();
    let result = rows(
        &mut session,
        "SELECT CONSTRAINT_NAME, CONSTRAINT_TYPE, STATUS, GENERATED FROM USER_CONSTRAINTS          WHERE TABLE_NAME = 'CONS_T' ORDER BY CONSTRAINT_TYPE",
    )
    .await;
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
    )
    .await;
    assert_eq!(varchar(&deferrable[0][0]), "NOT DEFERRABLE");
    assert_eq!(varchar(&deferrable[0][1]), "VALIDATED");
}

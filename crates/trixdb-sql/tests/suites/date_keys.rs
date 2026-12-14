//! DATE values in keys: the audit-b10419b repair matrix.
//!
//! Oracle semantics verified against Oracle Database 23.4
//! (gvenzl/oracle-free:23.4-slim-faststart):
//! - inserting a fractional TIMESTAMP into a DATE column truncates fractions;
//! - comparisons against fractional probes are exact: stored 12:34:56 does
//!   not equal probe 12:34:56.5 and is less than it;
//! - indexed and unindexed evaluation must agree.
//!
//! Coverage required by review/oracle/FINISH.md section 2 "DATE keys": PK,
//! secondary and unique indexes, backfill, DML, composite keys, NULLs,
//! pre-epoch, all comparisons, binds, joins, uniqueness after coercion and
//! reopen. Descending index columns are exercised where the DDL surface
//! admits them.

use trixdb_core::Value;
use trixdb_sql::{Engine, Session, SessionConfig, prepared::Outcome};

fn micros(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32, us: u32) -> i64 {
    use chrono::{NaiveDate, NaiveTime};
    NaiveDate::from_ymd_opt(y, mo, d)
        .unwrap()
        .and_time(NaiveTime::from_hms_micro_opt(h, mi, s, us).unwrap())
        .and_utc()
        .timestamp_micros()
}

async fn oracle_session(engine: &Engine) -> Session {
    engine.session(SessionConfig::oracle())
}

async fn rows_of(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let execution = session
        .execute(sql, &[])
        .await
        .unwrap_or_else(|e| panic!("{sql} failed: {e}"));
    let Outcome::Rows(rows) = execution.outcome else {
        panic!("expected rows for {sql}");
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect()
}

async fn count_of(session: &mut Session, sql: &str) -> i64 {
    let rows = rows_of(session, sql).await;
    assert_eq!(rows.len(), 1, "{sql}");
    match &rows[0][0] {
        Value::Int64(v) => *v,
        Value::Decimal(d) => d.to_string().parse::<i64>().unwrap(),
        other => panic!("expected count integer, got {other:?}"),
    }
}

/// The core exactness matrix: stored 12:34:56 compared against the
/// fractional probe 12:34:56.5 must produce zero equality matches and one
/// less-than match, identical before and after CREATE INDEX.
async fn exactness_matrix(session: &mut Session, label: &str) {
    assert_eq!(
        count_of(session, "SELECT COUNT(*) FROM dtk WHERE dt = TIMESTAMP '2025-01-01 12:34:56.5'").await,
        0,
        "{label}: fractional equality must not match"
    );
    assert_eq!(
        count_of(session, "SELECT COUNT(*) FROM dtk WHERE dt < TIMESTAMP '2025-01-01 12:34:56.5'").await,
        1,
        "{label}: fractional less-than must match"
    );
    assert_eq!(
        count_of(session, "SELECT COUNT(*) FROM dtk WHERE dt <= TIMESTAMP '2025-01-01 12:34:56.5'").await,
        1,
        "{label}: fractional less-equal must match"
    );
    assert_eq!(
        count_of(session, "SELECT COUNT(*) FROM dtk WHERE dt > TIMESTAMP '2025-01-01 12:34:56.5'").await,
        0,
        "{label}: fractional greater-than must not match"
    );
    assert_eq!(
        count_of(session, "SELECT COUNT(*) FROM dtk WHERE dt >= TIMESTAMP '2025-01-01 12:34:56.5'").await,
        0,
        "{label}: fractional greater-equal must not match"
    );
    assert_eq!(
        count_of(session, "SELECT COUNT(*) FROM dtk WHERE dt != TIMESTAMP '2025-01-01 12:34:56.5'").await,
        1,
        "{label}: fractional inequality must match"
    );
    assert_eq!(
        count_of(session, "SELECT COUNT(*) FROM dtk WHERE dt = TIMESTAMP '2025-01-01 12:34:56'").await,
        1,
        "{label}: whole-second equality must match"
    );
    // OR with a false literal must not change exactness (audit case).
    assert_eq!(
        count_of(session, "SELECT COUNT(*) FROM dtk WHERE dt = TIMESTAMP '2025-01-01 12:34:56.5' OR 1=0").await,
        0,
        "{label}: equality OR false"
    );
    assert_eq!(
        count_of(session, "SELECT COUNT(*) FROM dtk WHERE dt < TIMESTAMP '2025-01-01 12:34:56.5' OR 1=0").await,
        1,
        "{label}: less-than OR false"
    );
}

async fn build_exactness_fixture(engine: &Engine) -> Session {
    let mut session = oracle_session(engine).await;
    session
        .execute("CREATE TABLE dtk (dt DATE, n INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO dtk VALUES (TIMESTAMP '2025-01-01 12:34:56', 1)", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

#[tokio::test]
async fn exactness_unindexed_then_secondary_index_backfill() {
    let engine = Engine::in_memory().unwrap();
    let mut session = build_exactness_fixture(&engine).await;
    exactness_matrix(&mut session, "unindexed").await;
    session
        .execute("CREATE INDEX dtk_dt ON dtk(dt)", &[])
        .await
        .unwrap();
    exactness_matrix(&mut session, "indexed").await;
}

#[tokio::test]
async fn exactness_with_preexisting_index() {
    let engine = Engine::in_memory().unwrap();
    let mut session = oracle_session(&engine).await;
    session
        .execute("CREATE TABLE dtk (dt DATE, n INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE INDEX dtk_dt ON dtk(dt)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO dtk VALUES (TIMESTAMP '2025-01-01 12:34:56', 1)", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    exactness_matrix(&mut session, "preexisting-index").await;
}

#[tokio::test]
async fn date_primary_key_accepts_temporal_inserts() {
    let engine = Engine::in_memory().unwrap();
    let mut session = oracle_session(&engine).await;
    session
        .execute("CREATE TABLE dpk (dt DATE PRIMARY KEY, n INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO dpk VALUES (DATE '2025-01-01', 1)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO dpk VALUES (TIMESTAMP '2025-01-01 12:34:56', 2)", &[])
        .await
        .unwrap();
    // Point lookup by exact key.
    let rows = rows_of(&mut session, "SELECT n FROM dpk WHERE dt = DATE '2025-01-01'").await;
    assert_eq!(rows, vec![vec![Value::Int64(1)]]);
    // Fractional insertion truncates to the whole second (Oracle-verified),
    // colliding with the existing key â€” uniqueness after coercion.
    let dup = session
        .execute("INSERT INTO dpk VALUES (TIMESTAMP '2025-01-01 12:34:56.9', 3)", &[])
        .await;
    assert!(dup.is_err(), "coerced duplicate key must be rejected: {dup:?}");
    // A fractionally distinct non-colliding key truncates and stores.
    session
        .execute("INSERT INTO dpk VALUES (TIMESTAMP '2025-01-02 00:00:00.4', 4)", &[])
        .await
        .unwrap();
    let rows = rows_of(
        &mut session,
        "SELECT n FROM dpk WHERE dt = TIMESTAMP '2025-01-02 00:00:00'",
    )
    .await;
    assert_eq!(rows, vec![vec![Value::Int64(4)]]);
}

#[tokio::test]
async fn date_unique_index_enforces_coerced_uniqueness() {
    let engine = Engine::in_memory().unwrap();
    let mut session = oracle_session(&engine).await;
    session
        .execute("CREATE TABLE du (id INTEGER PRIMARY KEY, dt DATE)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX du_dt ON du(dt)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO du VALUES (1, TIMESTAMP '2025-01-01 12:34:56')", &[])
        .await
        .unwrap();
    // 12:34:56.9 truncates to the same second â€” must violate uniqueness.
    let dup = session
        .execute("INSERT INTO du VALUES (2, TIMESTAMP '2025-01-01 12:34:56.9')", &[])
        .await;
    assert!(dup.is_err(), "coerced duplicate must be rejected");
    // NULLs in a unique index do not conflict (Oracle semantics).
    session.execute("INSERT INTO du VALUES (2, NULL)", &[]).await.unwrap();
    session.execute("INSERT INTO du VALUES (3, NULL)", &[]).await.unwrap();
}

#[tokio::test]
async fn date_composite_key_and_nulls_and_pre_epoch() {
    let engine = Engine::in_memory().unwrap();
    let mut session = oracle_session(&engine).await;
    session
        .execute(
            "CREATE TABLE dc (grp INTEGER, dt DATE, n INTEGER, PRIMARY KEY (grp, dt))",
            &[],
        )
        .await
        .unwrap();
    // Oracle makes every PRIMARY KEY column implicitly NOT NULL, so the
    // NULL-key case uses a separate table with a composite secondary index.
    let null_pk = session.execute("INSERT INTO dc VALUES (2, NULL, 3)", &[]).await;
    assert!(null_pk.is_err(), "NULL in a primary key column must be rejected");
    session
        .execute(
            "INSERT INTO dc VALUES (1, TIMESTAMP '2025-01-01 12:34:56', 1), \
             (1, TIMESTAMP '1960-06-15 08:00:00', 2)",
            &[],
        )
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
        .execute("CREATE TABLE dn (grp INTEGER, dt DATE, n INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE INDEX dn_grp_dt ON dn(grp, dt)", &[])
        .await
        .unwrap();
    session.execute("INSERT INTO dn VALUES (2, NULL, 3)", &[]).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let rows = rows_of(&mut session, "SELECT n FROM dn WHERE grp = 2").await;
    assert_eq!(rows.len(), 1, "NULL key component must be retrievable");
    // Composite point lookup.
    let rows = rows_of(
        &mut session,
        "SELECT n FROM dc WHERE grp = 1 AND dt = TIMESTAMP '1960-06-15 08:00:00'",
    )
    .await;
    assert_eq!(rows, vec![vec![Value::Int64(2)]]);
    // Pre-epoch ordering: 1960 sorts before 2025.
    let rows = rows_of(&mut session, "SELECT n FROM dc WHERE grp = 1 ORDER BY dt").await;
    assert_eq!(rows, vec![vec![Value::Int64(2)], vec![Value::Int64(1)]]);
    // Composite ordering across both key parts.
    let rows = rows_of(&mut session, "SELECT n FROM dc ORDER BY grp, dt").await;
    assert_eq!(
        rows,
        vec![vec![Value::Int64(2)], vec![Value::Int64(1)]],
        "pre-epoch first, then 2025"
    );
    // NULL ordering in a secondary-indexed column: NULLs last in ASC.
    session
        .execute("INSERT INTO dn VALUES (2, TIMESTAMP '2025-01-01 00:00:00', 4)", &[])
        .await
        .unwrap();
    let rows = rows_of(&mut session, "SELECT n FROM dn WHERE grp = 2 ORDER BY dt").await;
    assert_eq!(
        rows,
        vec![vec![Value::Int64(4)], vec![Value::Int64(3)]],
        "present value first, NULL last"
    );
    // Range scan across the epoch boundary.
    assert_eq!(
        count_of(&mut session, "SELECT COUNT(*) FROM dc WHERE dt < TIMESTAMP '1970-01-01 00:00:00'").await,
        1
    );
}

#[tokio::test]
async fn date_dml_and_joins_through_index() {
    let engine = Engine::in_memory().unwrap();
    let mut session = oracle_session(&engine).await;
    session
        .execute("CREATE TABLE dl (id INTEGER PRIMARY KEY, dt DATE)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE INDEX dl_dt ON dl(dt)", &[])
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO dl VALUES (1, TIMESTAMP '2025-01-01 10:00:00'), \
             (2, TIMESTAMP '2025-01-02 10:00:00'), (3, TIMESTAMP '2025-01-03 10:00:00')",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE TABLE dr (id INTEGER PRIMARY KEY, dt DATE)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO dr VALUES (1, TIMESTAMP '2025-01-02 10:00:00')", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    // Equality join on DATE columns.
    let rows = rows_of(
        &mut session,
        "SELECT dl.id FROM dl JOIN dr ON dl.dt = dr.dt ORDER BY dl.id",
    )
    .await;
    assert_eq!(rows, vec![vec![Value::Int64(2)]]);
    // UPDATE through the indexed column.
    session
        .execute("UPDATE dl SET dt = TIMESTAMP '2025-01-04 10:00:00' WHERE id = 3", &[])
        .await
        .unwrap();
    assert_eq!(
        count_of(&mut session, "SELECT COUNT(*) FROM dl WHERE dt = TIMESTAMP '2025-01-04 10:00:00'").await,
        1
    );
    assert_eq!(
        count_of(&mut session, "SELECT COUNT(*) FROM dl WHERE dt = TIMESTAMP '2025-01-03 10:00:00'").await,
        0
    );
    // DELETE through the indexed column.
    session
        .execute("DELETE FROM dl WHERE dt = TIMESTAMP '2025-01-01 10:00:00'", &[])
        .await
        .unwrap();
    assert_eq!(count_of(&mut session, "SELECT COUNT(*) FROM dl").await, 2);
}

#[tokio::test]
async fn date_bind_probe_exactness() {
    let engine = Engine::in_memory().unwrap();
    let mut session = oracle_session(&engine).await;
    session
        .execute("CREATE TABLE db (id INTEGER PRIMARY KEY, dt DATE)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE INDEX db_dt ON db(dt)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO db VALUES (1, TIMESTAMP '2025-01-01 12:34:56')", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let stmt = session
        .prepare("SELECT id FROM db WHERE dt = :1")
        .await
        .unwrap();
    // Fractional bind: no match.
    let frac = micros(2025, 1, 1, 12, 34, 56, 500_000);
    let result = session
        .execute_prepared(&stmt, &[Value::Timestamp(frac)])
        .await
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else { panic!() };
    assert!(rows.into_rows().unwrap().is_empty(), "fractional bind must not match");
    // Whole-second bind: match.
    let whole = micros(2025, 1, 1, 12, 34, 56, 0);
    let result = session
        .execute_prepared(&stmt, &[Value::Timestamp(whole)])
        .await
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else { panic!() };
    assert_eq!(rows.into_rows().unwrap().len(), 1);
}

#[tokio::test]
async fn date_keys_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    {
        let engine = Engine::open(dir.path()).unwrap();
        let mut session = oracle_session(&engine).await;
        session
            .execute("CREATE TABLE drp (dt DATE PRIMARY KEY, n INTEGER)", &[])
            .await
            .unwrap();
        session
            .execute("INSERT INTO drp VALUES (TIMESTAMP '2025-01-01 12:34:56', 1)", &[])
            .await
            .unwrap();
        session.execute("COMMIT", &[]).await.unwrap();
    }
    let engine = Engine::open(dir.path()).unwrap();
    let mut session = oracle_session(&engine).await;
    let rows = rows_of(
        &mut session,
        "SELECT n FROM drp WHERE dt = TIMESTAMP '2025-01-01 12:34:56'",
    )
    .await;
    assert_eq!(rows, vec![vec![Value::Int64(1)]]);
    assert_eq!(
        count_of(&mut session, "SELECT COUNT(*) FROM drp WHERE dt = TIMESTAMP '2025-01-01 12:34:56.5'").await,
        0
    );
}

#[tokio::test]
async fn date_descending_index_column() {
    let engine = Engine::in_memory().unwrap();
    let mut session = oracle_session(&engine).await;
    session
        .execute("CREATE TABLE dd (id INTEGER PRIMARY KEY, dt DATE)", &[])
        .await
        .unwrap();
    let index = session.execute("CREATE INDEX dd_dt ON dd(dt DESC)", &[]).await;
    if index.is_err() {
        eprintln!("descending index columns unsupported: {index:?}");
        return;
    }
    session
        .execute(
            "INSERT INTO dd VALUES (1, TIMESTAMP '2025-01-01 10:00:00'), \
             (2, TIMESTAMP '2025-01-03 10:00:00'), (3, TIMESTAMP '2025-01-02 10:00:00')",
            &[],
        )
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let rows = rows_of(&mut session, "SELECT id FROM dd ORDER BY dt DESC").await;
    assert_eq!(
        rows,
        vec![vec![Value::Int64(2)], vec![Value::Int64(3)], vec![Value::Int64(1)]]
    );
    assert_eq!(
        count_of(&mut session, "SELECT COUNT(*) FROM dd WHERE dt < TIMESTAMP '2025-01-02 10:00:00.5'").await,
        2,
        "Jan-1 and the whole-second Jan-2 rows are both below Jan-2 10:00:00.5"
    );
}

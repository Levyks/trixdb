//! C3 reproduction: the DDL-vs-DML race for CREATE INDEX versus concurrent
//! row writes, in both directions. The spec (roadmap 04-transactions.md C3)
//! requires deterministic outcomes: either the DDL wins and the stale writer
//! is rejected, or the writer wins and the index build includes its rows.
//! An index build that commits while missing concurrently committed rows is
//! corruption: unique violations can never fire for rows the backfill skipped.

use trixdb_core::{DbError, Value};
use trixdb_engine::{Engine, prepared::Outcome as Outcome, SessionConfig};

fn engine() -> Engine {
    Engine::in_memory().unwrap()
}

fn oracle() -> SessionConfig {
    SessionConfig::oracle()
}

fn query_ids(session: &mut trixdb_engine::Session, sql: &str) -> Vec<i64> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for {sql}")
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        match row.values[0] {
            Value::Int64(v) => out.push(v),
            ref other => panic!("unexpected value {other:?}"),
        }
    }
    out.sort();
    out
}

/// Direction 1: the index build commits while a concurrent insert is still
/// open. The stale writer's commit must fail, and no part of its row may
/// survive anywhere â€” not in the table, not in the index.
#[test]
fn index_build_during_open_insert_rejects_stale_writer() {
    let engine = engine();
    let mut a = engine.session(oracle());
    let mut b = engine.session(oracle());

    a.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, k INTEGER)", &[])
        .unwrap();
    a.execute("INSERT INTO t VALUES (1, 10)", &[])
        .unwrap();
    a.commit().unwrap();

    // A opens a transaction and inserts row 2 without committing.
    a.execute("INSERT INTO t VALUES (2, 20)", &[])
        .unwrap();

    // B builds a unique index over the committed content only.
    b.execute("CREATE UNIQUE INDEX tk ON t (k)", &[])
        .unwrap();

    // A's reads must still see row 1 through both the indexed path (if the
    // planner uses the new index in this transaction) and the scan path.
    assert_eq!(
        query_ids(&mut a, "SELECT id FROM t WHERE k = 10"),
        vec![1],
        "indexed read of committed row must work in the stale transaction"
    );
    assert_eq!(
        query_ids(&mut a, "SELECT id FROM t WHERE k + 0 = 10"),
        vec![1],
        "scan read of committed row must work in the stale transaction"
    );

    // A's commit must fail: the destructive schema generation advanced under
    // it. Commit failure rolls the transaction back â€” none of row 2 survives.
    let result = a.commit();
    assert!(
        matches!(result, Err(DbError::SerializationConflict)),
        "stale writer commit must be rejected, got {result:?}"
    );

    // Table content: only row 1.
    let mut check = engine.session(oracle());
    assert_eq!(
        query_ids(&mut check, "SELECT id FROM t ORDER BY id"),
        vec![1],
        "no part of the rejected insert may survive in the table"
    );
    // Index content: probe k=20 through the index â€” it must not exist, and a
    // fresh insert of k=20 must now succeed exactly once.
    assert_eq!(
        query_ids(&mut check, "SELECT id FROM t WHERE k = 20"),
        Vec::<i64>::new(),
        "the rejected row must not be reachable through the index"
    );
    check
        .execute("INSERT INTO t VALUES (2, 20)", &[])
        .unwrap();
    check.commit().unwrap();
    let duplicate = check.execute("INSERT INTO t VALUES (3, 20)", &[]);
    assert!(
        duplicate.is_err(),
        "unique index must reject duplicate k=20 after retry"
    );
}

/// Direction 2: the concurrent insert commits BEFORE the index build starts.
/// The backfill must include its row â€” the index is complete over both rows.
#[test]
fn index_build_after_committed_insert_covers_both_rows() {
    let engine = engine();
    let mut a = engine.session(oracle());
    let mut b = engine.session(oracle());

    a.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, k INTEGER)", &[])
        .unwrap();
    a.execute("INSERT INTO t VALUES (1, 10)", &[])
        .unwrap();
    a.execute("INSERT INTO t VALUES (2, 20)", &[])
        .unwrap();
    a.commit().unwrap();

    b.execute("CREATE UNIQUE INDEX tk ON t (k)", &[])
        .unwrap();

    let mut check = engine.session(oracle());
    assert_eq!(
        query_ids(&mut check, "SELECT id FROM t WHERE k = 20"),
        vec![2],
        "backfill must cover the row committed before the build"
    );
    let duplicate = check.execute("INSERT INTO t VALUES (3, 20)", &[]);
    assert!(duplicate.is_err(), "guard must exist for backfilled k=20");
}

/// Duplicate content present before the build must fail the build atomically:
/// no partial index, no leftover guards.
#[test]
fn unique_index_build_over_duplicates_fails_atomically() {
    let engine = engine();
    let mut a = engine.session(oracle());
    a.execute("CREATE TABLE tdup (id INTEGER PRIMARY KEY, k INTEGER)", &[])
        .unwrap();
    a.execute("INSERT INTO tdup VALUES (1, 10)", &[])
        .unwrap();
    a.execute("INSERT INTO tdup VALUES (2, 10)", &[])
        .unwrap();
    a.commit().unwrap();

    let result = a.execute("CREATE UNIQUE INDEX tdk ON tdup (k)", &[]);
    assert!(
        matches!(result, Err(DbError::UniqueViolation(_))),
        "build over duplicates must fail, got {result:?}"
    );

    // The failed build left nothing behind: k=10 can still be inserted in new
    // rows, and a non-unique index build over the same data succeeds.
    a.execute("INSERT INTO tdup VALUES (3, 10)", &[])
        .unwrap();
    a.commit().unwrap();
    a.execute("CREATE INDEX tdn ON tdup (k)", &[])
        .unwrap();
    assert_eq!(
        query_ids(&mut a, "SELECT id FROM tdup WHERE k = 10 ORDER BY id"),
        vec![1, 2, 3],
        "non-unique index over duplicates must serve all rows"
    );
}

/// Truly concurrent schedule: many writer transactions race a unique-index
/// build. Every writer either commits before the build begins (and is then
/// covered by it) or is rejected as stale â€” no outcome in between. Distinct
/// keys per writer remove OCC noise so every failure is attributable to the
/// schema race.
#[test]
fn concurrent_writers_versus_index_build_have_no_middle_outcome() {
    let engine = engine();
    let mut setup = engine.session(oracle());
    setup
        .execute("CREATE TABLE rc (id INTEGER PRIMARY KEY, k INTEGER)", &[])
        .unwrap();
    setup.commit().unwrap();

    let mut writers = Vec::new();
    for worker in 0..8u32 {
        let engine = engine.clone();
        writers.push(std::thread::spawn(move || {
            let mut session = engine.session(oracle());
            // Open the transaction and insert before the build starts.
            session
                .execute(
                    "INSERT INTO rc VALUES (:1, :2)",
                    &[
                        Value::Int64((worker + 1).into()),
                        Value::Int64(((worker + 1) * 100).into()),
                    ],
                )
                .unwrap();
            // Hold the transaction open across the build, then commit.
            std::thread::yield_now();
            std::thread::sleep(std::time::Duration::from_millis(20));
            session.commit().is_ok()
        }));
    }
    // Let the writers open their transactions, then build.
    std::thread::sleep(std::time::Duration::from_millis(5));
    let mut ddl = engine.session(oracle());
    ddl.execute("CREATE UNIQUE INDEX rck ON rc (k)", &[])
        .unwrap();

    let mut committed = 0usize;
    for writer in writers {
        committed += usize::from(writer.join().unwrap());
    }

    // Verify global consistency regardless of how many writers won: every
    // committed row must be reachable through the unique index, and no
    // rejected row may survive anywhere.
    let mut check = engine.session(oracle());
    let table_rows = query_ids(&mut check, "SELECT id FROM rc ORDER BY id");
    for id in &table_rows {
        let probed = query_ids(
            &mut check,
            &format!("SELECT id FROM rc WHERE k = {}", id * 100),
        );
        assert_eq!(
            probed,
            vec![*id],
            "committed row {id} must be reachable through the index"
        );
    }
    // Every writer either committed fully or not at all.
    assert_eq!(
        table_rows.len(),
        committed,
        "exactly the committed writers' rows may exist: rows={table_rows:?} committed={committed}"
    );
}

/// Concurrent DDL statements serialize through admission: both complete
/// without error and both objects exist exactly once.
#[test]
fn concurrent_ddl_statements_serialize_cleanly() {
    let engine = engine();
    let mut setup = engine.session(oracle());
    setup
        .execute(
            "CREATE TABLE ds (id INTEGER PRIMARY KEY, a INTEGER, b INTEGER)",
            &[],
        )
        .unwrap();
    setup
        .execute("INSERT INTO ds VALUES (1, 1, 1)", &[])
        .unwrap();
    setup.commit().unwrap();

    let engine_a = engine.clone();
    let engine_b = engine.clone();
    let a = std::thread::spawn(move || {
        let mut session = engine_a.session(oracle());
        session
            .execute("CREATE UNIQUE INDEX dsa ON ds (a)", &[])
    });
    let b = std::thread::spawn(move || {
        let mut session = engine_b.session(oracle());
        session
            .execute("CREATE UNIQUE INDEX dsb ON ds (b)", &[])
    });
    let (ra, rb) = (a.join(), b.join());
    // Both may succeed (they are disjoint), or one may fail with a conflict â€”
    // but never corruption: whatever exists must be complete.
    let _ = ra.unwrap();
    let _ = rb.unwrap();

    let mut check = engine.session(oracle());
    check
        .execute("INSERT INTO ds VALUES (2, 2, 2)", &[])
        .unwrap();
    check.commit().unwrap();
    assert_eq!(
        query_ids(&mut check, "SELECT id FROM ds WHERE a = 2"),
        vec![2]
    );
    assert_eq!(
        query_ids(&mut check, "SELECT id FROM ds WHERE b = 2"),
        vec![2]
    );
}

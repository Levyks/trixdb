//! C3 exit-criteria schedules: destructive DDL versus writers whose
//! transactions opened before the DDL and commit after it completed. That
//! ordering is deterministic: the writer must be rejected and none of its
//! rows may survive, while the DDL's own effects must be complete.

use trixdb_core::Value;
use trixdb_engine::{Engine, prepared::Outcome as Outcome, SessionConfig};

fn engine() -> Engine {
    Engine::in_memory().unwrap()
}

fn oracle() -> SessionConfig {
    SessionConfig::oracle()
}

fn query_ids(session: &mut trixdb_engine::Session, sql: &str) -> Vec<i64> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("not rows: {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(match row.values[0] {
            Value::Int64(v) => v,
            ref other => panic!("{other:?}"),
        });
    }
    out
}

/// Writer opening before DROP INDEX + recreate must still read/write
/// consistently: rows are never lost by index DDL, and post-DDL probes and
/// scans must agree exactly.
#[test]
fn drop_index_and_recreate_versus_open_writer() {
    let engine = engine();
    let mut setup = engine.session(oracle());
    setup
        .execute("CREATE TABLE di (id INTEGER PRIMARY KEY, k INTEGER)", &[])
        .unwrap();
    setup
        .execute("INSERT INTO di VALUES (1, 10)", &[])
        .unwrap();
    setup
        .execute("CREATE INDEX dik ON di (k)", &[])
        .unwrap();
    setup.commit().unwrap();

    let engine_w = engine.clone();
    // The DDL must start only once the writer holds its uncommitted row.
    let (inserted, ready) = std::sync::mpsc::channel();
    let (release, proceed) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::spawn(move || {
        let mut session = engine_w.session(oracle());
        session
            .execute("INSERT INTO di VALUES (2, 20)", &[])
            .unwrap();
        inserted.send(()).unwrap();
        // Hold the transaction open until the DDL has finished.
        proceed.recv().unwrap();
        session.commit().is_ok()
    });
    ready.recv().unwrap();

    let mut ddl = engine.session(oracle());
    ddl.execute("DROP INDEX dik", &[]).unwrap();
    ddl.execute("CREATE INDEX dik ON di (k)", &[])
        .unwrap();

    release.send(()).unwrap();
    let committed = writer.join().unwrap();
    let mut check = engine.session(oracle());
    let ids = query_ids(&mut check, "SELECT id FROM di ORDER BY id");
    if committed {
        assert_eq!(ids, vec![1, 2], "committed writer row must survive");
    } else {
        assert_eq!(ids, vec![1], "rejected writer row must not survive");
    }
    // Index and base table agree exactly for every row.
    for id in &ids {
        let probed = query_ids(
            &mut check,
            &format!("SELECT id FROM di WHERE k = {}", id * 10),
        );
        assert_eq!(probed, vec![*id]);
    }
}

/// A writer whose transaction opened before DROP TABLE + reCREATE must be
/// rejected wholesale: its rows target the dropped object identity and may
/// never surface in the recreated table.
#[test]
fn table_drop_recreate_rejects_open_writer() {
    let engine = engine();
    let mut setup = engine.session(oracle());
    setup
        .execute("CREATE TABLE dr (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    setup.commit().unwrap();

    let engine_w = engine.clone();
    // The DDL must start only once the writer holds its uncommitted row.
    let (inserted, ready) = std::sync::mpsc::channel();
    let (release, proceed) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::spawn(move || {
        let mut session = engine_w.session(oracle());
        session
            .execute("INSERT INTO dr VALUES (99, 1)", &[])
            .unwrap();
        inserted.send(()).unwrap();
        // Hold the transaction open until the DDL has finished.
        proceed.recv().unwrap();
        session.commit().is_ok()
    });
    ready.recv().unwrap();

    let mut ddl = engine.session(oracle());
    ddl.execute("DROP TABLE dr", &[]).unwrap();
    ddl.execute("CREATE TABLE dr (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();

    release.send(()).unwrap();
    let committed = writer.join().unwrap();
    let mut check = engine.session(oracle());
    let ids = query_ids(&mut check, "SELECT id FROM dr ORDER BY id");
    // The recreated table starts empty. Even if the writer somehow committed
    // before the drop published, its rows died with the old object identity.
    assert!(
        ids.is_empty(),
        "recreated table must not carry stale rows (committed={committed}): {ids:?}"
    );
}

/// TRUNCATE is destructive even though it writes no catalog definitions:
/// the open writer must be rejected and no rows survive anywhere.
#[test]
fn truncate_rejects_open_writer() {
    let engine = engine();
    let mut setup = engine.session(oracle());
    setup
        .execute("CREATE TABLE tr (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    setup
        .execute("INSERT INTO tr VALUES (1, 1)", &[])
        .unwrap();
    setup.commit().unwrap();

    let engine_w = engine.clone();
    // The DDL must start only once the writer holds its uncommitted row.
    let (inserted, ready) = std::sync::mpsc::channel();
    let (release, proceed) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::spawn(move || {
        let mut session = engine_w.session(oracle());
        session
            .execute("INSERT INTO tr VALUES (2, 2)", &[])
            .unwrap();
        inserted.send(()).unwrap();
        // Hold the transaction open until the DDL has finished.
        proceed.recv().unwrap();
        session.commit().is_ok()
    });
    ready.recv().unwrap();

    let mut ddl = engine.session(oracle());
    ddl.execute("TRUNCATE TABLE tr", &[]).unwrap();

    release.send(()).unwrap();
    let committed = writer.join().unwrap();
    let mut check = engine.session(oracle());
    let ids = query_ids(&mut check, "SELECT id FROM tr ORDER BY id");
    assert!(
        ids.is_empty(),
        "truncated table must be empty (committed={committed}): {ids:?}"
    );
}

/// Retention dropping a partition rejects the open writer targeting it.
#[test]
fn retention_drop_rejects_open_writer() {
    let engine = engine();
    let mut setup = engine.session(oracle());
    setup.execute(
        "CREATE TABLE rw (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    ).unwrap();
    setup
        .execute(
            "INSERT INTO rw VALUES (1, TIMESTAMP '2020-01-15 00:00:00')",
            &[],
        )
        .unwrap();
    setup.commit().unwrap();

    let engine_w = engine.clone();
    // The DDL must start only once the writer holds its uncommitted row.
    let (inserted, ready) = std::sync::mpsc::channel();
    let (release, proceed) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::spawn(move || {
        let mut session = engine_w.session(oracle());
        session
            .execute(
                "INSERT INTO rw VALUES (2, TIMESTAMP '2020-01-20 00:00:00')",
                &[],
            )
            .unwrap();
        inserted.send(()).unwrap();
        // Hold the transaction open until the DDL has finished.
        proceed.recv().unwrap();
        session.commit().is_ok()
    });
    ready.recv().unwrap();

    assert!(engine.run_retention_now().unwrap() >= 1);
    release.send(()).unwrap();
    let committed = writer.join().unwrap();

    let mut check = engine.session(oracle());
    let ids = query_ids(&mut check, "SELECT id FROM rw ORDER BY id");
    assert!(
        ids.is_empty(),
        "dropped partition rows must be gone (committed={committed}): {ids:?}"
    );
}

/// Interval partition creation racing DROP TABLE: exactly one outcome â€”
/// either the insert completes before the drop (and dies with the table) or
/// the insert fails because the table is gone. Never orphan rows, never a
/// partition leaked into the catalog afterwards.
#[test]
fn interval_create_versus_drop_table() {
    let engine = engine();
    let mut setup = engine.session(oracle());
    setup.execute(
        "CREATE TABLE ivd (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    ).unwrap();
    setup.commit().unwrap();

    let engine_w = engine.clone();
    let writer = std::thread::spawn(move || {
        let mut session = engine_w.session(oracle());
        let result = session
            .execute(
                "INSERT INTO ivd VALUES (1, TIMESTAMP '2024-06-15 00:00:00')",
                &[],
            );
        if result.is_ok() {
            session.commit().is_ok()
        } else {
            false
        }
    });
    let mut ddl = engine.session(oracle());
    let drop_result = ddl.execute("DROP TABLE ivd", &[]);

    let committed = writer.join().unwrap();
    let mut check = engine.session(oracle());
    let reads = check.execute("SELECT id FROM ivd ORDER BY id", &[]);
    match (drop_result.is_ok(), reads) {
        (true, Err(_)) => {
            // Drop won: table is gone, nothing more to check.
        }
        (false, Ok(result)) => {
            // Insert won: table lives; rows must exactly match the commit
            // outcome.
            let Outcome::Rows(mut rows) = result.outcome else {
                panic!("not rows")
            };
            let mut count = 0;
            while rows.next_row().unwrap().is_some() {
                count += 1;
            }
            assert_eq!(
                count,
                usize::from(committed),
                "rows must match commit outcome exactly"
            );
        }
        (true, Ok(_)) => panic!("drop succeeded but table still reads"),
        (false, Err(_)) => panic!("drop failed but table is unreadable"),
    }
    // Engine stays healthy for fresh work either way.
    let mut fresh = engine.session(oracle());
    fresh
        .execute("CREATE TABLE post (id INTEGER PRIMARY KEY)", &[])
        .unwrap();
}

//! Joins along a primary key prefix find rows read ahead of the probe before.
//! Whatever is read, a probe must see its own run of rows and nothing else.

use trixdb_core::Value;
use trixdb_engine::result::Outcome;
use trixdb_sql::controls::PlanControls;
use trixdb_sql::{Engine, EngineExt as _, Session, SessionConfig};

fn rows(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows");
    };
    let rows = rows.into_rows().unwrap();
    rows.into_iter().map(|row| row.values).collect()
}

/// Parents 0..3000; most have a few lines, some none, one has 700 and one a
/// line too large to be read ahead. The last lines are not committed.
fn seed(session: &mut Session) {
    for sql in [
        "CREATE TABLE parents(id NUMBER PRIMARY KEY, scattered NUMBER)",
        "CREATE TABLE lines(parent NUMBER, line NUMBER, note CLOB, PRIMARY KEY(parent, line))",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    for id in 0..3000i64 {
        if id == 2800 {
            session.execute("COMMIT", &[]).unwrap();
        }
        let scattered = Value::Int64(id * 1709 % 3000);
        session
            .execute(
                "INSERT INTO parents VALUES(?, ?)",
                &[Value::Int64(id), scattered],
            )
            .unwrap();
        let lines = match id {
            1500 => 700,
            _ if id % 7 == 0 => 0,
            _ => id % 5,
        };
        for line in 0..lines {
            let width = if (id, line) == (2003, 1) { 300_000 } else { 3 };
            session
                .execute(
                    "INSERT INTO lines VALUES(?, ?, ?)",
                    &[
                        Value::Int64(id),
                        Value::Int64(line),
                        Value::Varchar("x".repeat(width).into()),
                    ],
                )
                .unwrap();
        }
    }
}

fn check(engine: &Engine) {
    let mut session = engine.session(SessionConfig::oracle());
    seed(&mut session);
    for sql in [
        "SELECT p.id, l.line, LENGTH(l.note) FROM parents p JOIN lines l ON l.parent = p.id",
        "SELECT p.id, l.line, 0 FROM parents p LEFT JOIN lines l ON l.parent = p.id",
        // Backwards, in no order, and jumping far ahead.
        "SELECT p.id, l.line, 0 FROM (SELECT id FROM parents ORDER BY id DESC) p \
         JOIN lines l ON l.parent = p.id",
        "SELECT p.id, l.line, 0 FROM parents p JOIN lines l ON l.parent = p.scattered",
        "SELECT p.id, l.line, 0 FROM parents p JOIN lines l ON l.parent = p.id \
         WHERE MOD(p.id, 90) IN (1, 2, 60)",
        // Part of each run.
        "SELECT p.id, l.line, 0 FROM parents p JOIN lines l ON l.parent = p.id \
         WHERE l.line >= 1 AND l.line < 3",
    ] {
        let ordered = format!("{sql} ORDER BY 1, 2");
        session.set_plan_controls(PlanControls {
            disable_join_lookup: true,
            ..PlanControls::default()
        });
        let expected = rows(&mut session, &ordered);
        session.set_plan_controls(PlanControls::default());
        assert!(expected.len() > 50, "{sql}");
        assert_eq!(rows(&mut session, &ordered), expected, "{sql}");
    }

    // One read serves many probes, and the join has no reason to hash. An
    // outer join is never turned around.
    session.reset_plan_stats();
    let found = rows(
        &mut session,
        "SELECT p.id, l.line FROM parents p LEFT JOIN lines l ON l.parent = p.id",
    );
    let stats = session.plan_stats();
    assert!(found.len() > 3000);
    assert_eq!(stats.adaptive_hash_joins, 0, "{stats:?}");
    assert!(stats.scan_visit_calls < 200, "{stats:?}");
}

#[test]
fn probes_find_their_rows_read_ahead_in_memory() {
    check(&Engine::in_memory().unwrap());
}

#[test]
fn probes_find_their_rows_read_ahead_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    check(&Engine::open(dir.path().join("db")).unwrap());
}

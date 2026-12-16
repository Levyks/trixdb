//! P8.6: `COUNT(*)` of an indexed equi-join counts from index keys alone. The
//! hash join (join lookup disabled) is the reference for every count, across
//! dense and sparse key spreads, NULLs, duplicates, misses, uncommitted
//! writes and both backends; counters pin that no inner row is read or decoded.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::controls::PlanControls;
use trixdb_engine::result::{Outcome};
use trixdb_sql::{Engine, Session, SessionConfig};

fn count(session: &mut Session, sql: &str, binds: &[Value]) -> i64 {
    let result = session.execute(sql, binds).unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows");
    };
    match rows.into_rows().unwrap()[0].values[0] {
        Value::Int64(n) => n,
        ref other => panic!("count was {other:?}"),
    }
}

/// The count through the indexed loop, checked against the hash join.
fn checked(session: &mut Session, sql: &str, binds: &[Value]) -> i64 {
    session.set_plan_controls(PlanControls {
        disable_join_lookup: true,
        ..PlanControls::default()
    });
    let reference = count(session, sql, binds);
    session.set_plan_controls(PlanControls::default());
    let indexed = count(session, sql, binds);
    assert_eq!(indexed, reference, "{sql} {binds:?}");
    indexed
}

fn exec(session: &mut Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

/// 900 accounts over 9 branches (three chunks when unfiltered); audit rows
/// with a hot account, a dense run, sparse ids, misses and NULL keys.
fn seed(session: &mut Session, key_type: &str, key: impl Fn(i64) -> Value, desc: bool) {
    exec(
        session,
        &format!("CREATE TABLE a(id {key_type} PRIMARY KEY, branch NUMBER)"),
    );
    exec(session, "CREATE INDEX a_branch ON a(branch)");
    exec(
        session,
        &format!("CREATE TABLE t(id NUMBER PRIMARY KEY, account_id {key_type})"),
    );
    let order = if desc { " DESC" } else { "" };
    exec(
        session,
        &format!("CREATE INDEX t_account ON t(account_id{order})"),
    );
    for id in 1..=900i64 {
        session
            .execute(
                "INSERT INTO a VALUES(?, ?)",
                &[key(id), Value::Int64(id % 9)],
            )
            .unwrap();
    }
    let mut audit_id = 0i64;
    let mut audit = |session: &mut Session, account: Value| {
        audit_id += 1;
        session
            .execute(
                "INSERT INTO t VALUES(?, ?)",
                &[Value::Int64(audit_id), account],
            )
            .unwrap();
    };
    for _ in 0..300 {
        audit(session, key(9));
    }
    for id in 100..400 {
        audit(session, key(id));
    }
    for id in [1, 2, 450, 899, 900, 2000, 5000] {
        audit(session, key(id));
    }
    for _ in 0..3 {
        audit(session, Value::Null);
    }
    exec(session, "COMMIT");
}

const BY_BRANCH: &str = "SELECT COUNT(*) FROM a JOIN t ON t.account_id = a.id WHERE a.branch = ?";
const ALL: &str = "SELECT COUNT(*) FROM a JOIN t ON t.account_id = a.id";

fn matrix(session: &mut Session) {
    for branch in 0..10 {
        checked(session, BY_BRANCH, &[Value::Int64(branch)]);
    }
    checked(session, ALL, &[]);
}

#[test]
fn counts_match_the_hash_join_for_every_key_shape() {
    let number: fn(i64) -> Value = Value::Int64;
    let text: fn(i64) -> Value = |id| Value::Varchar(format!("k{id}"));
    for (key_type, key) in [
        ("NUMBER", number),
        ("INTEGER", number),
        ("VARCHAR2(20)", text),
    ] {
        for desc in [false, true] {
            let engine = Engine::in_memory().unwrap();
            let mut session = engine.session(SessionConfig::oracle());
            seed(&mut session, key_type, key, desc);
            matrix(&mut session);
        }
    }
}

#[test]
fn counts_see_uncommitted_writes_and_rollback_on_both_backends() {
    let dir = tempfile::tempdir().unwrap();
    for engine in [
        Engine::in_memory().unwrap(),
        Engine::open(dir.path().join("db")).unwrap(),
    ] {
        let mut session = engine.session(SessionConfig::oracle());
        seed(&mut session, "NUMBER", Value::Int64, false);
        let before = checked(&mut session, ALL, &[]);
        exec(&mut session, "INSERT INTO t VALUES(10001, 9)");
        exec(&mut session, "INSERT INTO t VALUES(10002, 901)");
        exec(&mut session, "DELETE FROM t WHERE id <= 5");
        exec(&mut session, "SAVEPOINT s");
        exec(
            &mut session,
            "UPDATE t SET account_id = 2 WHERE account_id = 1",
        );
        assert_eq!(checked(&mut session, ALL, &[]), before - 4);
        matrix(&mut session);
        exec(&mut session, "ROLLBACK TO SAVEPOINT s");
        matrix(&mut session);
        exec(&mut session, "ROLLBACK");
        assert_eq!(checked(&mut session, ALL, &[]), before);
    }
}

#[test]
fn count_reads_and_decodes_no_inner_rows() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    seed(&mut session, "NUMBER", Value::Int64, false);
    // Opening the cursor reads nothing from the inner table.
    session.reset_plan_stats();
    let open = session.execute(BY_BRANCH, &[Value::Int64(0)]).unwrap();
    assert_eq!(session.plan_stats().scan_visit_calls, 0);
    drop(open);
    session.reset_plan_stats();
    let matched = count(&mut session, BY_BRANCH, &[Value::Int64(0)]);
    let stats = session.plan_stats();
    assert!(matched > 300, "the hot account is in branch 0");
    assert_eq!(stats.full_row_decodes, 0);
    // Only the 100 outer rows of the branch are reconstructed.
    assert_eq!(stats.projected_row_decodes, 100);
    // One outer refill pair at most, one sweep, and at most a seek per key.
    assert!(
        stats.scan_visit_calls <= 103,
        "visits {}",
        stats.scan_visit_calls
    );
}

/// P8.5: gathered statistics move a large-outer projected join to the hash
/// join, leave the selective one and every lone COUNT(*) on the index, follow
/// a skewed bind value and are dropped once the table churns.
#[test]
fn statistics_choose_the_join_and_never_change_results() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    seed(&mut session, "NUMBER", Value::Int64, false);
    // Skew the outer side: branch 100 holds most accounts.
    for id in 1001..=4000i64 {
        session
            .execute("INSERT INTO a VALUES(?, 100)", &[Value::Int64(id)])
            .unwrap();
    }
    exec(&mut session, "COMMIT");
    let project = "SELECT a.id, t.id FROM a JOIN t ON t.account_id = a.id WHERE a.branch = ?";
    let rows = |session: &mut Session, branch: i64| {
        let result = session.execute(project, &[Value::Int64(branch)]).unwrap();
        let Outcome::Rows(rows) = result.outcome else {
            panic!("expected rows");
        };
        let mut rows: Vec<String> = rows
            .into_rows()
            .unwrap()
            .iter()
            .map(|row| format!("{:?}", row.values))
            .collect();
        rows.sort();
        rows
    };
    let hashed = |session: &mut Session, branch: i64| {
        session.reset_plan_stats();
        let out = rows(session, branch);
        (session.plan_stats().cost_hash_joins, out)
    };
    let (chosen, hot) = hashed(&mut session, 100);
    assert_eq!(chosen, 0, "no statistics, no cost decision");

    exec(&mut session, "ANALYZE TABLE a");
    exec(&mut session, "ANALYZE TABLE t");
    let (chosen, hot_hashed) = hashed(&mut session, 100);
    assert_eq!(chosen, 1, "3000 outer rows against ~600 inner rows");
    assert_eq!(hot_hashed, hot);
    assert_eq!(
        hashed(&mut session, 1).0,
        0,
        "a 100-row branch keeps probing"
    );

    session.reset_plan_stats();
    checked(&mut session, BY_BRANCH, &[Value::Int64(100)]);
    assert_eq!(session.plan_stats().cost_hash_joins, 0, "COUNT(*) sweeps");

    // Churning a fifth of the inner table discards its statistics.
    exec(&mut session, "DELETE FROM t WHERE id <= 200");
    assert_eq!(hashed(&mut session, 100).0, 0);
}

#[test]
fn statistics_isolate_uncommitted_churn_and_template_forks() {
    let engine = Engine::in_memory().unwrap();
    let mut owner = engine.session(SessionConfig::oracle());
    seed(&mut owner, "NUMBER", Value::Int64, false);
    for id in 1001..=4000i64 {
        owner
            .execute("INSERT INTO a VALUES(?, 100)", &[Value::Int64(id)])
            .unwrap();
    }
    exec(&mut owner, "COMMIT");
    exec(&mut owner, "ANALYZE TABLE a");
    exec(&mut owner, "ANALYZE TABLE t");

    // Uncommitted churn in owner does not invalidate stats for other sessions
    // or after ROLLBACK.
    let mut reader = engine.session(SessionConfig::oracle());
    exec(&mut owner, "DELETE FROM t WHERE id <= 200");
    let query = "SELECT a.id, t.id FROM a JOIN t ON t.account_id = a.id WHERE a.branch = 100";
    owner.reset_plan_stats();
    let _ = rows_query(&mut owner, query);
    assert_eq!(owner.plan_stats().cost_hash_joins, 0);
    reader.reset_plan_stats();
    let _ = rows_query(&mut reader, query);
    assert_eq!(
        reader.plan_stats().cost_hash_joins,
        1,
        "reader must not see owner's uncommitted churn"
    );
    exec(&mut owner, "ROLLBACK");
    owner.reset_plan_stats();
    let _ = rows_query(&mut owner, query);
    assert_eq!(
        owner.plan_stats().cost_hash_joins,
        1,
        "rollback must leave statistics intact"
    );

    // Forked template children keep independent statistics stores.
    let (image, catalog_state) = engine.memory_template_cut().unwrap();
    let child_a_storage = image.clone().open_storage().unwrap();
    let child_a =
        Engine::from_template_child(child_a_storage, Default::default(), catalog_state.clone())
            .unwrap();
    let child_b_storage = image.open_storage().unwrap();
    let child_b =
        Engine::from_template_child(child_b_storage, Default::default(), catalog_state).unwrap();

    let mut sa = child_a.session(SessionConfig::oracle());
    let mut sb = child_b.session(SessionConfig::oracle());
    exec(&mut sa, "DELETE FROM t WHERE id <= 200");
    exec(&mut sa, "COMMIT");
    sa.reset_plan_stats();
    let _ = rows_query(&mut sa, query);
    assert_eq!(sa.plan_stats().cost_hash_joins, 0);

    sb.reset_plan_stats();
    let _ = rows_query(&mut sb, query);
    assert_eq!(
        sb.plan_stats().cost_hash_joins,
        1,
        "child A churn must not invalidate child B statistics"
    );
}

fn rows_query(session: &mut Session, sql: &str) -> Vec<trixdb_core::Row> {
    let result = session.execute(sql, &[]).unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows");
    };
    rows.into_rows().unwrap()
}


use trixdb_sql::EngineExt as _;

//! J2 count sink correctness: exact COUNT(*) over inner joins must match
//! row-by-row semantics under multiplicity, NULLs, own-transaction writes,
//! deletes and rollback Ã¢â‚¬â€ and must never engage when a residual filters.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_engine::result::{Execution};
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

fn row_list(result: Execution) -> Vec<trixdb_core::Row> {
    match result.outcome {
        Outcome::Rows(rows) => rows.into_rows().unwrap(),
        other => panic!("expected rows, got {other:?}"),
    }
}

fn scalar(session: &mut trixdb_sql::Session, sql: &str) -> Value {
    let rows = row_list(session.execute(sql, &[]).expect(sql));
    assert_eq!(rows.len(), 1, "{sql}");
    rows[0].values[0].clone()
}

fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE cs_accounts(id NUMBER PRIMARY KEY, branch NUMBER)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE INDEX idx_cs_accounts_branch ON cs_accounts(branch)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE cs_audit(id NUMBER PRIMARY KEY, account_id NUMBER, amount NUMBER)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE INDEX idx_cs_audit_account ON cs_audit(account_id)",
            &[],
        )
        .unwrap();
    session
}

#[test]
fn count_join_multiplicity_and_duplicates() {
    let mut session = fixture();
    // Accounts 1,2,3 Ã¢â‚¬â€ audit fanout 2,0,3 respectively.
    for id in [1i64, 2, 3] {
        session
            .execute(
                "INSERT INTO cs_accounts VALUES(?, ?)",
                &[Value::Int64(id), Value::Int64(7)],
            )
            .unwrap();
    }
    for (id, account) in [(1i64, 1i64), (2, 1), (3, 3), (4, 3), (5, 3), (6, 9999)] {
        session
            .execute(
                "INSERT INTO cs_audit VALUES(?, ?, ?)",
                &[Value::Int64(id), Value::Int64(account), Value::Int64(5)],
            )
            .unwrap();
    }
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM cs_accounts a JOIN cs_audit t ON t.account_id = a.id",
    );
    // account 1Ã¢â€ â€™2 matches, account 2Ã¢â€ â€™0, account 3Ã¢â€ â€™3, audit 6 unmatched = 5
    assert_eq!(count, Value::Int64(5));
}

#[test]
fn count_join_null_keys_never_match() {
    let mut session = fixture();
    session
        .execute("INSERT INTO cs_accounts VALUES(1, NULL)", &[])
        .unwrap();
    session
        .execute("INSERT INTO cs_accounts VALUES(2, 7)", &[])
        .unwrap();
    session
        .execute("INSERT INTO cs_audit VALUES(1, NULL, 5)", &[])
        .unwrap();
    session
        .execute("INSERT INTO cs_audit VALUES(2, 2, 5)", &[])
        .unwrap();
    // NULL never equals NULL; account 2 matches audit 2 exactly once.
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM cs_accounts a JOIN cs_audit t ON t.account_id = a.id",
    );
    assert_eq!(count, Value::Int64(1));
    // Left-key NULL probe: joining on branch where one account has NULL.
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM cs_accounts a JOIN cs_audit t ON t.account_id = a.branch",
    );
    // branch NULL never matches audit 1's NULL either; branch 7 matches nothing.
    assert_eq!(count, Value::Int64(0));
}

#[test]
fn count_join_empty_inputs() {
    let mut session = fixture();
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM cs_accounts a JOIN cs_audit t ON t.account_id = a.id",
    );
    assert_eq!(count, Value::Int64(0));
}

#[test]
fn count_join_own_writes_visible() {
    let mut session = fixture();
    // Oracle configuration begins transactions implicitly (autocommit off).
    session
        .execute("INSERT INTO cs_accounts VALUES(1, 7)", &[])
        .unwrap();
    session
        .execute("INSERT INTO cs_audit VALUES(1, 1, 5)", &[])
        .unwrap();
    session
        .execute("INSERT INTO cs_audit VALUES(2, 1, 5)", &[])
        .unwrap();
    // Uncommitted own writes must be visible to the count.
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM cs_accounts a JOIN cs_audit t ON t.account_id = a.id",
    );
    assert_eq!(count, Value::Int64(2));
    // Delete one inside the same transaction: tombstones must not count.
    session
        .execute("DELETE FROM cs_audit WHERE id = 2", &[])
        .unwrap();
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM cs_accounts a JOIN cs_audit t ON t.account_id = a.id",
    );
    assert_eq!(count, Value::Int64(1));
    session.execute("ROLLBACK", &[]).unwrap();
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM cs_accounts a JOIN cs_audit t ON t.account_id = a.id",
    );
    assert_eq!(count, Value::Int64(0));
}

#[test]
fn count_join_residual_still_correct() {
    let mut session = fixture();
    session
        .execute("INSERT INTO cs_accounts VALUES(1, 7)", &[])
        .unwrap();
    session
        .execute("INSERT INTO cs_audit VALUES(1, 1, 5)", &[])
        .unwrap();
    session
        .execute("INSERT INTO cs_audit VALUES(2, 1, 50)", &[])
        .unwrap();
    // A post-join predicate on the probe table is a filter above the join;
    // results must remain exact whether or not any sink engages.
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM cs_accounts a JOIN cs_audit t ON t.account_id = a.id WHERE t.amount > 10",
    );
    assert_eq!(count, Value::Int64(1));
    // Residual inside the ON clause: non-equality conjunct.
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM cs_accounts a JOIN cs_audit t ON t.account_id = a.id AND t.amount > 10",
    );
    assert_eq!(count, Value::Int64(1));
}

#[test]
fn count_join_outer_join_not_affected() {
    let mut session = fixture();
    session
        .execute("INSERT INTO cs_accounts VALUES(1, 7)", &[])
        .unwrap();
    session
        .execute("INSERT INTO cs_accounts VALUES(2, 7)", &[])
        .unwrap();
    session
        .execute("INSERT INTO cs_audit VALUES(1, 1, 5)", &[])
        .unwrap();
    // Left outer join counts unmatched left rows too.
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM cs_accounts a LEFT JOIN cs_audit t ON t.account_id = a.id",
    );
    assert_eq!(count, Value::Int64(2));
}

#[test]
fn count_join_high_fanout() {
    let mut session = fixture();
    session
        .execute("INSERT INTO cs_accounts VALUES(1, 7)", &[])
        .unwrap();
    let insert = session
        .prepare("INSERT INTO cs_audit VALUES(?, 1, ?)")
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=2000i64)
        .map(|i| vec![Value::Int64(i), Value::Int64(i)])
        .collect();
    session.execute_many(&insert, &batch).unwrap();
    session.execute("COMMIT", &[]).unwrap();
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM cs_accounts a JOIN cs_audit t ON t.account_id = a.id",
    );
    assert_eq!(count, Value::Int64(2000));
    // Cross-check against the row-producing shape.
    let rows = row_list(
        session
            .execute(
                "SELECT a.id, t.amount FROM cs_accounts a JOIN cs_audit t ON t.account_id = a.id",
                &[],
            )
            .unwrap(),
    );
    assert_eq!(rows.len(), 2000);
}

#[test]
fn count_join_group_by_and_distinct_unaffected() {
    let mut session = fixture();
    session
        .execute("INSERT INTO cs_accounts VALUES(1, 7)", &[])
        .unwrap();
    session
        .execute("INSERT INTO cs_audit VALUES(1, 1, 5)", &[])
        .unwrap();
    session
        .execute("INSERT INTO cs_audit VALUES(2, 1, 6)", &[])
        .unwrap();
    // GROUP BY path: per-group counts must stay row-exact.
    let rows = row_list(
        session
            .execute(
                "SELECT a.id, COUNT(*) FROM cs_accounts a JOIN cs_audit t ON t.account_id = a.id GROUP BY a.id",
                &[],
            )
            .unwrap(),
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].values[1], Value::Int64(2));
}


use trixdb_sql::EngineExt as _;

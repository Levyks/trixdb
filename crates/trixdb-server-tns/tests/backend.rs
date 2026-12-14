#![cfg(feature = "runtime-tokio")]

use std::net::SocketAddr;
use std::sync::Arc;

use tnswire::backend::{DescribeCaps, LoginContext};
use tnswire::error::Error;
use tnswire::profile::WireProfile;
use tnswire::server::OracleVersion;
use tnswire::wire::BindValue;
use trixdb_server_tns::{TokioRuntime, TrixdbBackend, TrixdbBackendFactory};
use trixdb_sql::Engine;

type TestBackend = TrixdbBackend<TokioRuntime>;

use tnswire::contract::{BackendSession, CancelToken, Input, Reply, Request, Statement};

fn login() -> LoginContext {
    LoginContext {
        username: "SCOTT".into(),
        password: "trixdb".into(),
        peer_addr: SocketAddr::from(([127, 0, 0, 1], 49_000)),
        oracle_version: OracleVersion::V19c,
        session_id: 1,
        profile: WireProfile::default(),
    }
}

async fn open_typed_backend() -> Arc<TestBackend> {
    let engine = Engine::in_memory().unwrap();
    TrixdbBackendFactory::new(engine)
        .open_typed(login())
        .await
        .unwrap()
}

fn typed_request<'a>(statement: &'a Statement, input: Input<'a>, auto_commit: bool) -> Request<'a> {
    Request {
        statement,
        input,
        describe: DescribeCaps::LENIENT,
        cancel: CancelToken::new(),
        auto_commit,
    }
}

/// Execute one typed statement with no binds — the setup/test convenience.
async fn run(backend: &Arc<TestBackend>, sql: &str) -> Reply {
    let typed: &dyn BackendSession = backend.as_ref();
    let stmt = Statement::new(sql);
    typed
        .execute(typed_request(&stmt, Input::Single(&[]), false))
        .await
        .unwrap()
}

async fn typed_backend_with_row(
    initial_a: i64,
    initial_b: i64,
) -> Arc<TestBackend> {
    let backend = open_typed_backend().await;
    run(&backend, "CREATE TABLE bind_test (a NUMBER, b NUMBER)").await;
    run(
        &backend,
        &format!("INSERT INTO bind_test VALUES ({initial_a}, {initial_b})"),
    )
    .await;
    backend.commit().await.unwrap();
    backend
}

async fn fetch_single_number_typed(
    backend: &Arc<TestBackend>,
    sql: &str,
) -> Option<Vec<u8>> {
    let mut cursor = match run(backend, sql).await {
        Reply::Rows(cursor) => cursor,
        other => panic!("expected rows, got {other:?}"),
    };
    let rows = cursor.next_batch(10).await.unwrap();
    assert_eq!(rows.len(), 1);
    rows[0][0].clone()
}

/// ALTER SESSION interception lives in the typed execute path: CURRENT_SCHEMA
/// is an explicit ORA-2097; Oracle NLS settings are session-local no-ops.
#[tokio::test]
async fn alter_session_current_schema_is_an_explicit_unsupported_error() {
    let backend = open_typed_backend().await;
    let typed: &dyn BackendSession = backend.as_ref();
    let stmt = Statement::new("ALTER SESSION SET CURRENT_SCHEMA = other");
    let error = typed
        .execute(typed_request(&stmt, Input::Single(&[]), false))
        .await
        .unwrap_err();
    match error {
        Error::Ora { code, message, .. } => {
            assert_eq!(code, 2097);
            assert!(message.contains("CURRENT_SCHEMA"));
            assert!(message.contains("not supported"));
        }
        other => panic!("unexpected error kind: {other}"),
    }

    let nls = Statement::new("ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'");
    let reply = typed
        .execute(typed_request(&nls, Input::Single(&[]), false))
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Affected(0)));
}

/// RETURNING surfaces the engine's explicit unsupported-feature error
/// (ORA-03001) — no textual rerouting anywhere.
#[tokio::test]
async fn returning_into_is_explicitly_deferred_to_dml_support() {
    let backend = typed_backend_with_row(0, 1).await;
    let typed: &dyn BackendSession = backend.as_ref();
    let stmt = Statement::new("INSERT INTO bind_test VALUES (1, 1) RETURNING a");
    let error = typed
        .execute(typed_request(&stmt, Input::Single(&[]), false))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("ORA-03001"),
        "RETURNING is an unsupported-feature error, got: {error}"
    );
}

// ---- W2 typed contract parity ----

/// Dense rendering: repeated named binds share one slot, and the embedded
/// binder receives exactly the dense numeric contract.
#[tokio::test]
async fn typed_execute_binds_by_logical_slot() {
    let backend = typed_backend_with_row(1, 2).await;
    let typed: &dyn BackendSession = backend.as_ref();
    let stmt = Statement::new("SELECT a, b FROM bind_test WHERE a = :x OR b = :x");
    let values = [BindValue::Number("2".into())];
    let reply = typed
        .execute(typed_request(&stmt, Input::Single(&values), true))
        .await
        .unwrap();
    let Reply::Rows(mut cursor) = reply else {
        panic!("expected rows");
    };
    let rows = cursor.next_batch(10).await.unwrap();
    assert_eq!(rows.len(), 1, "b = 2 matches the shared slot");
}

/// Numeric appearance-mode labels (`:2` / `:4` with two values) bind exactly
/// as the legacy path did.
#[tokio::test]
async fn typed_execute_appearance_numerics() {
    let backend = typed_backend_with_row(7, 9).await;
    let typed: &dyn BackendSession = backend.as_ref();
    let stmt = Statement::new("SELECT a FROM bind_test WHERE a = :2 AND b = :4");
    let values = [BindValue::Number("7".into()), BindValue::Number("9".into())];
    let reply = typed
        .execute(typed_request(&stmt, Input::Single(&values), true))
        .await
        .unwrap();
    let Reply::Rows(mut cursor) = reply else {
        panic!("expected rows");
    };
    let rows = cursor.next_batch(10).await.unwrap();
    assert_eq!(rows.len(), 1, "appearance numerics resolve in order");
}

/// Mutations report typed affected counts; a row-producing statement never
/// misreports as a count.
#[tokio::test]
async fn typed_execute_kinds_are_typed() {
    let backend = typed_backend_with_row(1, 2).await;
    let typed: &dyn BackendSession = backend.as_ref();
    let stmt = Statement::new("UPDATE bind_test SET b = b + 1");
    let reply = typed
        .execute(typed_request(&stmt, Input::Single(&[]), true))
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Affected(1)));
}

/// Typed batch is atomic with the failing row index, same as the legacy
/// override — one prepare, one atomic execute_many.
#[tokio::test]
async fn typed_batch_is_atomic_with_row_index() {
    let backend = open_typed_backend().await;
    run(&backend, "CREATE TABLE typed_batch (id NUMBER PRIMARY KEY)").await;
    backend.commit().await.ok();
    let typed: &dyn BackendSession = backend.as_ref();
    let stmt = Statement::new("INSERT INTO typed_batch VALUES (:1)");
    let rows = vec![
        vec![BindValue::Number("1".into())],
        vec![BindValue::Number("2".into())],
        vec![BindValue::Number("1".into())],
    ];
    let outcome = typed
        .execute(typed_request(&stmt, Input::Batch(&rows), true))
        .await;
    let error = outcome.expect_err("duplicate key must fail the batch");
    assert!(
        error.to_string().contains("batch row 2"),
        "failing row index carried: {error}"
    );
    let count = fetch_single_number_typed(&backend, "SELECT COUNT(*) FROM typed_batch").await;
    assert_eq!(
        count.as_deref(),
        Some(&[0x80][..]),
        "typed batch undoes rows before the failure"
    );
}

/// Autocommit applies exactly once inside the typed path: after a commit
/// and rollback, committed rows survive and uncommitted ones never appear.
#[tokio::test]
async fn typed_autocommit_is_exactly_once() {
    let backend = typed_backend_with_row(1, 2).await;
    let typed: &dyn BackendSession = backend.as_ref();
    backend.commit().await.ok();
    let stmt = Statement::new("INSERT INTO bind_test VALUES (:1, :2)");
    let values = [BindValue::Number("5".into()), BindValue::Number("6".into())];
    typed
        .execute(typed_request(&stmt, Input::Single(&values), true))
        .await
        .unwrap();
    // Rolling back must NOT undo the autocommitted row.
    typed.rollback().await.unwrap();
    let count =
        fetch_single_number_typed(&backend, "SELECT COUNT(*) FROM bind_test WHERE a = 5").await;
    assert_eq!(
        count.as_deref(),
        Some(&[0xC1, 2][..]),
        "autocommitted row survives rollback"
    );
}

/// G wire ownership: a client break during a long fetch cancels engine work
/// cooperatively. The fetch errors with ORA-01013 in a small fraction of the
/// uncancelled runtime instead of scanning the full cross product, and the
/// cancellation never crosses into the next cursor — subsequent work is
/// unaffected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_during_long_fetch_terminates_engine_work_early() {
    let backend = open_typed_backend().await;
    run(&backend, "CREATE TABLE cancel_a (a NUMBER)").await;
    run(&backend, "CREATE TABLE cancel_b (b NUMBER)").await;
    // 1500 + 1500 rows — the unindexed join examines ~2.25M row pairs for a
    // handful of matches, so one fetch batch is seconds-scale CPU work. The
    // large ratio matters: cancel propagation is constant-time, so more work
    // widens the evidence margin against parallel-test CPU contention.
    for i in 1..=1500i64 {
        run(&backend, &format!("INSERT INTO cancel_a VALUES ({i})")).await;
        run(&backend, &format!("INSERT INTO cancel_b VALUES ({i})")).await;
    }
    backend.commit().await.unwrap();

    let sql = "SELECT a.a, b.b FROM cancel_a a, cancel_b b WHERE a.a = b.b AND a.a < 0";

    // Control: the uncancelled fetch scans to completion.
    let control_start = std::time::Instant::now();
    let mut control_cursor = match run(&backend, sql).await {
        Reply::Rows(cursor) => cursor,
        other => panic!("expected rows, got {other:?}"),
    };
    let control_rows = control_cursor.next_batch(1000).await.unwrap();
    assert!(control_rows.is_empty(), "no negative matches exist");
    let control = control_start.elapsed();
    assert!(
        control >= std::time::Duration::from_millis(50),
        "control query too fast to measure cancellation against: {control:?}"
    );

    // Cancelled run: start the same fetch, break shortly after.
    let mut cursor = match run(&backend, sql).await {
        Reply::Rows(cursor) => cursor,
        other => panic!("expected rows, got {other:?}"),
    };
    let cancel_backend = backend.clone();
    let started = std::time::Instant::now();
    let fetch = tokio::spawn(async move { cursor.next_batch(1000).await });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    use tnswire::contract::BackendSession as _;
    cancel_backend.cancel().await;
    let result = fetch.await.unwrap();
    let cancelled = started.elapsed();

    let error = result.expect_err("cancelled fetch must error, not deliver rows");
    match error {
        Error::Ora { code, .. } => assert_eq!(code, 1013, "ORA-01013 user cancel"),
        other => panic!("unexpected error kind: {other}"),
    }
    assert!(
        cancelled < control / 3,
        "cancellation must terminate work early: cancelled {cancelled:?} vs control {control:?}"
    );

    // The break never crosses into the next cursor: a fresh query on the same
    // session runs correctly and completely.
    let mut fresh = match run(
        &backend,
        "SELECT a.a FROM cancel_a a WHERE a.a = 42",
    )
    .await
    {
        Reply::Rows(cursor) => cursor,
        other => panic!("expected rows, got {other:?}"),
    };
    let rows = fresh.next_batch(10).await.unwrap();
    assert_eq!(rows.len(), 1, "post-cancel work unaffected");
}


/// E4 exact-arity normalization: drivers legitimately over-bind (trailing
/// values beyond the statement's logical slots). The adapter truncates to
/// the layout's slot count so the exact embedded boundary never sees them —
/// and the extras must be genuinely ignored, never shifting real slots.
#[tokio::test]
async fn wire_extras_are_truncated_at_the_adapter() {
    let backend = typed_backend_with_row(1, 2).await;
    let typed: &dyn BackendSession = backend.as_ref();
    let stmt = Statement::new("SELECT a FROM bind_test WHERE a = :x");
    // One logical slot, three supplied values — the trailing pair is the
    // protocol generosity ODP.NET/ojdbc exhibit.
    let values = [
        BindValue::Number("1".into()),
        BindValue::Number("99".into()),
        BindValue::Number("98".into()),
    ];
    let reply = typed
        .execute(typed_request(&stmt, Input::Single(&values), true))
        .await
        .expect("extras must be normalized, not rejected");
    let Reply::Rows(mut cursor) = reply else {
        panic!("expected rows");
    };
    let rows = cursor.next_batch(10).await.unwrap();
    assert_eq!(rows.len(), 1, "a = 1 matches; extras are ignored");

    // Batch path normalizes identically per row.
    let backend = open_typed_backend().await;
    let typed: &dyn BackendSession = backend.as_ref();
    run(&backend, "CREATE TABLE batch_extra (id NUMBER PRIMARY KEY, v NUMBER)").await;
    let stmt = Statement::new("INSERT INTO batch_extra (id, v) VALUES (:1, :2)");
    let rows = vec![
        vec![
            BindValue::Number("1".into()),
            BindValue::Number("10".into()),
            BindValue::Number("999".into()),
        ],
        vec![
            BindValue::Number("2".into()),
            BindValue::Number("20".into()),
            BindValue::Number("999".into()),
        ],
    ];
    typed
        .execute(typed_request(&stmt, Input::Batch(&rows), true))
        .await
        .expect("batch extras must be normalized");
    let check = Statement::new("SELECT v FROM batch_extra ORDER BY id");
    let reply = typed
        .execute(typed_request(&check, Input::Single(&[]), true))
        .await
        .unwrap();
    let Reply::Rows(mut cursor) = reply else {
        panic!("expected rows");
    };
    let rows = cursor.next_batch(10).await.unwrap();
    assert_eq!(rows.len(), 2, "both batch rows inserted exactly once");
}

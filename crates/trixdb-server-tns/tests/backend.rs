#![cfg(feature = "runtime-tokio")]

#[allow(unused_imports)]
use std::net::SocketAddr;
use std::sync::Arc;

use tnswire::backend::{DescribeCaps, LoginContext};
use tnswire::credentials::AuthProof;
use tnswire::error::Error;
use tnswire::profile::WireProfile;
use tnswire::server::OracleVersion;
use tnswire::wire::BindValue;
use trixdb_server_tns::{TnsLoginProof, TokioRuntime, TrixdbBackend, TrixdbBackendFactory};
use trixdb_sql::Engine;
use trixdb_sql::{DevCredentials, ListenerAuth};

/// A factory for a listener that accepts the development credential.
fn dev_factory(engine: Engine) -> TrixdbBackendFactory<TokioRuntime> {
    TrixdbBackendFactory::new(engine).auth(ListenerAuth::DevelopmentLoopback(
        DevCredentials::new("trixdb").unwrap(),
    ))
}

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
        proof: Some(AuthProof::new(TnsLoginProof::development("SCOTT"))),
    }
}

async fn open_typed_backend() -> Arc<TestBackend> {
    let engine = Engine::in_memory().unwrap();
    dev_factory(engine).open_typed(login()).await.unwrap()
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

async fn typed_backend_with_row(initial_a: i64, initial_b: i64) -> Arc<TestBackend> {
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

async fn fetch_single_number_typed(backend: &Arc<TestBackend>, sql: &str) -> Option<Vec<u8>> {
    let mut cursor = match run(backend, sql).await {
        Reply::Rows(cursor) => cursor,
        other => panic!("expected rows, got {other:?}"),
    };
    let rows = cursor.next_batch(10, usize::MAX).await.unwrap();
    assert_eq!(rows.len(), 1);
    rows.row(0).get(0).map(<[u8]>::to_vec)
}

/// ALTER SESSION reaches the engine for the settings it implements; the
/// others a driver sends at logon are session-local no-ops.
#[tokio::test]
async fn alter_session_current_schema_must_name_an_existing_schema() {
    let backend = open_typed_backend().await;
    let typed: &dyn BackendSession = backend.as_ref();
    let stmt = Statement::new("ALTER SESSION SET CURRENT_SCHEMA = other");
    let error = typed
        .execute(typed_request(&stmt, Input::Single(&[]), false))
        .await
        .unwrap_err();
    match error {
        Error::Ora { code, .. } => assert_eq!(code, 1435),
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
    let rows = cursor.next_batch(10, usize::MAX).await.unwrap();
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
    let rows = cursor.next_batch(10, usize::MAX).await.unwrap();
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

    // The range condition reads both sides so it cannot be pushed below the
    // join, which would empty it early.
    let sql = "SELECT a.a, b.b FROM cancel_a a, cancel_b b WHERE a.a = b.b AND a.a + b.b < 0";

    // Control: the uncancelled fetch scans to completion.
    let control_start = std::time::Instant::now();
    let mut control_cursor = match run(&backend, sql).await {
        Reply::Rows(cursor) => cursor,
        other => panic!("expected rows, got {other:?}"),
    };
    let control_rows = control_cursor.next_batch(1000, usize::MAX).await.unwrap();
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
    let fetch = tokio::spawn(async move { cursor.next_batch(1000, usize::MAX).await });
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
    let mut fresh = match run(&backend, "SELECT a.a FROM cancel_a a WHERE a.a = 42").await {
        Reply::Rows(cursor) => cursor,
        other => panic!("expected rows, got {other:?}"),
    };
    let rows = fresh.next_batch(10, usize::MAX).await.unwrap();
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
    let rows = cursor.next_batch(10, usize::MAX).await.unwrap();
    assert_eq!(rows.len(), 1, "a = 1 matches; extras are ignored");

    // Batch path normalizes identically per row.
    let backend = open_typed_backend().await;
    let typed: &dyn BackendSession = backend.as_ref();
    run(
        &backend,
        "CREATE TABLE batch_extra (id NUMBER PRIMARY KEY, v NUMBER)",
    )
    .await;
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
    let rows = cursor.next_batch(10, usize::MAX).await.unwrap();
    assert_eq!(rows.len(), 2, "both batch rows inserted exactly once");
}

#[tokio::test]
async fn read_only_backend_permits_reads_and_blocks_mutations_with_ora_01031() {
    let engine = Engine::in_memory().unwrap();
    {
        let mut s = engine.session(trixdb_sql::SessionConfig {
            schema: "SCOTT".into(),
            ..trixdb_sql::SessionConfig::oracle()
        });
        s.execute(
            "CREATE TABLE ro_items (id NUMBER PRIMARY KEY, v NUMBER)",
            &[],
        )
        .unwrap();
        s.execute("INSERT INTO ro_items VALUES (1, 10)", &[])
            .unwrap();
        s.execute("CREATE VIEW ro_view AS SELECT id, v FROM ro_items", &[])
            .unwrap();
        s.commit().unwrap();
    }

    let backend = dev_factory(engine)
        .read_only(true)
        .open_typed(login())
        .await
        .unwrap();
    let typed: &dyn BackendSession = backend.as_ref();

    // Permitted read-only / session-control / transaction statements.
    for sql in [
        "SELECT id, v FROM ro_view",
        "WITH cte AS (SELECT id FROM ro_view) SELECT * FROM cte",
        "EXPLAIN PLAN FOR SELECT id FROM ro_view",
        "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'",
        "SAVEPOINT sp_ro",
        "ROLLBACK TO SAVEPOINT sp_ro",
        "COMMIT",
        "ROLLBACK",
        "BEGIN NULL; END;",
        "DECLARE rc SYS_REFCURSOR; BEGIN OPEN rc FOR SELECT id FROM ro_view; :1 := rc; END;",
    ] {
        let stmt = Statement::new(sql);
        let reply = typed
            .execute(typed_request(&stmt, Input::Single(&[]), false))
            .await
            .unwrap_or_else(|e| panic!("expected read-only statement to succeed `{sql}`: {e}"));
        if let Reply::Rows(mut cursor) = reply {
            let _ = cursor.next_batch(10, usize::MAX).await.unwrap();
        }
    }

    // Blocked mutating / DDL / DCL / batch statements.
    for sql in [
        "INSERT INTO ro_items VALUES (2, 20)",
        "UPDATE ro_items SET v = 99 WHERE id = 1",
        "DELETE FROM ro_items WHERE id = 1",
        "MERGE INTO ro_items dst USING (SELECT 1 id FROM DUAL) src ON (dst.id = src.id) WHEN MATCHED THEN UPDATE SET v = 2",
        "CREATE TABLE ro_new (id NUMBER)",
        "ALTER TABLE ro_items ADD (extra NUMBER)",
        "DROP TABLE ro_items",
        "TRUNCATE TABLE ro_items",
        "CREATE USER ro_u IDENTIFIED BY pw",
        "GRANT SELECT ON ro_view TO PUBLIC",
        "BEGIN INSERT INTO ro_items VALUES (2, 20); END;",
    ] {
        let stmt = Statement::new(sql);
        let err = typed
            .execute(typed_request(&stmt, Input::Single(&[]), true))
            .await
            .expect_err(&format!("expected read-only rejection for `{sql}`"));
        match err {
            Error::Ora { code, .. } => assert_eq!(code, 1031, "`{sql}` got ORA-{code:05}"),
            other => panic!("expected ORA-01031 for `{sql}`, got {other}"),
        }
    }

    // Batch execution is also rejected with ORA-01031.
    let batch_stmt = Statement::new("INSERT INTO ro_items VALUES (:1, :2)");
    let batch_rows = vec![vec![
        BindValue::Number("2".into()),
        BindValue::Number("20".into()),
    ]];
    let err = typed
        .execute(typed_request(&batch_stmt, Input::Batch(&batch_rows), true))
        .await
        .expect_err("expected batch rejection in read-only mode");
    match err {
        Error::Ora { code, .. } => assert_eq!(code, 1031),
        other => panic!("expected ORA-01031 for batch, got {other}"),
    }
}

#[tokio::test]
async fn catalog_user_lacking_create_session_is_denied_ora_01045() {
    let engine = Engine::in_memory().unwrap();
    {
        let mut s = engine.session(trixdb_sql::SessionConfig::oracle());
        s.execute("CREATE USER locked_u IDENTIFIED BY pw", &[])
            .unwrap();
    }
    let lease = engine.authenticate("LOCKED_U", "pw").unwrap();
    let err = match TrixdbBackendFactory::new(engine)
        .open_typed(LoginContext {
            username: "locked_u".into(),
            password: String::new(),
            peer_addr: SocketAddr::from(([127, 0, 0, 1], 49_001)),
            oracle_version: OracleVersion::V19c,
            session_id: 2,
            profile: WireProfile::default(),
            proof: Some(AuthProof::new(TnsLoginProof::Catalog(lease))),
        })
        .await
    {
        Err(e) => e,
        Ok(_) => panic!("user without CREATE SESSION must be refused at open"),
    };
    match err {
        Error::Ora { code, .. } => assert_eq!(code, 1045, "got ORA-{code:05}"),
        other => panic!("expected ORA-01045, got {other}"),
    }
}

/// Statements that cannot be prepared still run through the typed path, and a
/// cached array-DML handle that DDL made stale is prepared again.
#[tokio::test]
async fn direct_only_statements_run_and_stale_batches_are_prepared_again() {
    let backend = open_typed_backend().await;
    let typed: &dyn BackendSession = backend.as_ref();
    for sql in [
        "CREATE TABLE d (id NUMBER)",
        "SAVEPOINT a",
        "BEGIN NULL; END;",
        "COMMIT",
    ] {
        run(&backend, sql).await;
    }
    let insert = Statement::new("INSERT INTO d VALUES (:1)");
    let rows = vec![
        vec![BindValue::Number("1".into())],
        vec![BindValue::Number("2".into())],
    ];
    typed
        .execute(typed_request(&insert, Input::Batch(&rows), true))
        .await
        .unwrap();
    run(&backend, "CREATE TABLE unrelated (id NUMBER)").await;
    let reply = typed
        .execute(typed_request(&insert, Input::Batch(&rows), true))
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Affected(2)));
}

/// A bind carries its Oracle type into describe: a NUMBER projection reports
/// NUMBER and exact arithmetic keeps the bound decimal value.
#[tokio::test]
async fn typed_number_bind_describes_number_and_keeps_its_value() {
    let backend = open_typed_backend().await;
    let typed: &dyn BackendSession = backend.as_ref();
    let stmt = Statement::new("SELECT :1, :1 + 1 FROM DUAL");
    let values = [BindValue::Number("42".into())];
    let reply = typed
        .execute(typed_request(&stmt, Input::Single(&values), false))
        .await
        .unwrap();
    let Reply::Rows(mut cursor) = reply else {
        panic!("expected rows");
    };
    assert_eq!(cursor.columns().len(), 2);
    for column in cursor.columns() {
        assert_eq!(
            column.oracle_type, 2,
            "NUMBER descriptor for {:?}",
            column.name
        );
    }
    let rows = cursor.next_batch(10, usize::MAX).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows.row(0).get(0),
        Some(tnswire::wire::encode_oracle_number_i64(42).as_slice())
    );
    assert_eq!(
        rows.row(0).get(1),
        Some(tnswire::wire::encode_oracle_number_i64(43).as_slice())
    );
}

/// Native numeric, interval and local-timestamp descriptors are not gated on
/// compact-thin describe capabilities: JDBC thin decodes the same Oracle
/// types as the reference server.
#[tokio::test]
async fn native_numeric_interval_and_ltz_descriptors_reach_jdbc_clients() {
    let backend = open_typed_backend().await;
    run(
        &backend,
        "CREATE TABLE wire_types (f BINARY_FLOAT, g BINARY_DOUBLE, \
         r TIMESTAMP WITH LOCAL TIME ZONE, s INTERVAL YEAR TO MONTH, \
         t INTERVAL DAY(3) TO SECOND(2))",
    )
    .await;
    let typed: &dyn BackendSession = backend.as_ref();
    let stmt = Statement::new("SELECT f, g, r, s, t FROM wire_types");
    let request = Request {
        statement: &stmt,
        input: Input::Single(&[]),
        describe: DescribeCaps::for_client(true, true, false, false),
        cancel: CancelToken::new(),
        auto_commit: false,
    };
    let reply = typed.execute(request).await.unwrap();
    let Reply::Rows(cursor) = reply else {
        panic!("expected rows");
    };
    let types: Vec<u8> = cursor.columns().iter().map(|c| c.oracle_type).collect();
    assert_eq!(types, [100, 101, 231, 182, 183]);
}

/// A national LOB keeps the NCLOB descriptor (type 112, national character
/// set form) for clients using the locator transport, with UTF-8 payload.
#[tokio::test]
async fn national_lob_describes_as_nclob_for_locator_clients() {
    let backend = open_typed_backend().await;
    run(&backend, "CREATE TABLE wire_nclob (n NCLOB, l CLOB)").await;
    run(
        &backend,
        "INSERT INTO wire_nclob VALUES ('a\u{f1}\u{20ac}\u{65e5}', 'a\u{f1}\u{20ac}\u{65e5}')",
    )
    .await;
    let typed: &dyn BackendSession = backend.as_ref();
    let stmt = Statement::new("SELECT n, l FROM wire_nclob");
    let request = Request {
        statement: &stmt,
        input: Input::Single(&[]),
        describe: DescribeCaps {
            lob_locators: true,
            ..DescribeCaps::LENIENT
        },
        cancel: CancelToken::new(),
        auto_commit: false,
    };
    let reply = typed.execute(request).await.unwrap();
    let Reply::Rows(mut cursor) = reply else {
        panic!("expected rows");
    };
    let columns = cursor.columns();
    assert_eq!(columns[0].oracle_type, 112);
    assert_eq!(columns[0].charset_form, 2, "NCLOB national character form");
    assert_eq!(columns[1].oracle_type, 112);
    assert_eq!(columns[1].charset_form, 1, "CLOB database character form");
    let rows = cursor.next_batch(10, usize::MAX).await.unwrap();
    assert_eq!(
        rows.row(0).get(0),
        Some("a\u{f1}\u{20ac}\u{65e5}".as_bytes())
    );
    assert_eq!(
        rows.row(0).get(1),
        Some("a\u{f1}\u{20ac}\u{65e5}".as_bytes())
    );
}

/// JDBC thin rewrites Oracle national literals to `u'\hhhh'` Unicode escape
/// literals on the wire; the Oracle frontend accepts them with NCHAR
/// semantics.
#[tokio::test]
async fn unicode_escape_literals_from_jdbc_parse_and_round_trip() {
    let backend = open_typed_backend().await;
    run(
        &backend,
        "CREATE TABLE wire_nat (c NCHAR(3), d NVARCHAR2(5), e VARCHAR2(20))",
    )
    .await;
    run(
        &backend,
        "INSERT INTO wire_nat VALUES (u'\\00e9', u'a\\00f1\\20ac\\65e5', 'a\u{f1}\u{20ac}\u{65e5}')",
    )
    .await;
    let typed: &dyn BackendSession = backend.as_ref();
    let stmt = Statement::new("SELECT c, d, e FROM wire_nat");
    let reply = typed
        .execute(typed_request(&stmt, Input::Single(&[]), false))
        .await
        .unwrap();
    let Reply::Rows(mut cursor) = reply else {
        panic!("expected rows");
    };
    let rows = cursor.next_batch(10, usize::MAX).await.unwrap();
    assert_eq!(rows.len(), 1);
    // NCHAR(3) is blank-padded to three characters and sent as UTF-16.
    let expected_c: Vec<u8> = "\u{e9}  "
        .encode_utf16()
        .flat_map(u16::to_be_bytes)
        .collect();
    assert_eq!(rows.row(0).get(0), Some(expected_c.as_slice()));
    let expected_d: Vec<u8> = "a\u{f1}\u{20ac}\u{65e5}"
        .encode_utf16()
        .flat_map(u16::to_be_bytes)
        .collect();
    assert_eq!(rows.row(0).get(1), Some(expected_d.as_slice()));
    assert_eq!(
        rows.row(0).get(2),
        Some("a\u{f1}\u{20ac}\u{65e5}".as_bytes())
    );
}

use trixdb_sql::EngineExt as _;

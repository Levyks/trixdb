use std::net::SocketAddr;
use std::sync::Arc;

use tnswire::backend::{DescribeCaps, LoginContext, OracleBackend, OracleBackendFactory};
use tnswire::error::Error;
use tnswire::profile::WireProfile;
use tnswire::server::OracleVersion;
use tnswire::wire::{self, BindStyle, BindValue};
use trixdb_server_tns::TrixdbBackendFactory;
use trixdb_sql::Engine;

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

async fn open_backend() -> Arc<dyn OracleBackend> {
    let engine = Engine::in_memory().unwrap();
    TrixdbBackendFactory::new(engine)
        .open_session(login())
        .await
        .unwrap()
}

async fn backend_with_row(initial_a: i64, initial_b: i64) -> Arc<dyn OracleBackend> {
    let backend = open_backend().await;
    backend
        .execute_ddl("CREATE TABLE bind_test (a NUMBER, b NUMBER)", &[])
        .await
        .unwrap();
    backend
        .execute_simple(
            &format!("INSERT INTO bind_test VALUES ({initial_a}, {initial_b})"),
            &[],
        )
        .await
        .unwrap();
    backend
}

async fn fetch_single_number(backend: &Arc<dyn OracleBackend>, sql: &str) -> Option<Vec<u8>> {
    let mut cursor = backend
        .open_cursor(sql, &[], DescribeCaps::LENIENT)
        .await
        .unwrap();
    let rows = cursor.next_batch(10).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].len(), 1);
    rows[0][0].clone()
}

#[tokio::test]
async fn reordered_numeric_binds_follow_first_appearance_vector() {
    let backend = backend_with_row(0, 1).await;
    let oracle_sql = "UPDATE bind_test SET a = :2 WHERE b = :1";
    let bound = wire::bind_parameters(
        oracle_sql,
        &[BindValue::Number("1".into()), BindValue::Number("2".into())],
        BindStyle::PassThrough,
    )
    .unwrap();
    assert_eq!(bound.sql, oracle_sql);
    assert_eq!(
        bound.binds,
        vec![BindValue::Number("2".into()), BindValue::Number("1".into())]
    );

    let affected = backend
        .execute_simple(&bound.sql, &bound.binds)
        .await
        .unwrap();
    assert_eq!(affected, 1);
    assert_eq!(
        fetch_single_number(&backend, "SELECT a FROM bind_test WHERE b = 1").await,
        Some(wire::encode_oracle_number_i64(2))
    );
}

#[tokio::test]
async fn repeated_named_bind_uses_one_first_appearance_value() {
    let backend = backend_with_row(0, 7).await;
    let oracle_sql = "UPDATE bind_test SET a = :name WHERE b = :name";
    let bound = wire::bind_parameters(
        oracle_sql,
        &[BindValue::Number("7".into())],
        BindStyle::PassThrough,
    )
    .unwrap();
    assert_eq!(bound.sql, oracle_sql);
    assert_eq!(bound.binds, vec![BindValue::Number("7".into())]);

    let affected = backend
        .execute_simple(&bound.sql, &bound.binds)
        .await
        .unwrap();
    assert_eq!(affected, 1);
    assert_eq!(
        fetch_single_number(&backend, "SELECT a FROM bind_test WHERE b = 7").await,
        Some(wire::encode_oracle_number_i64(7))
    );
}

#[tokio::test]
async fn alter_session_current_schema_is_an_explicit_unsupported_error() {
    let backend = open_backend().await;
    let result = backend
        .session_statement("ALTER SESSION SET CURRENT_SCHEMA = other")
        .await
        .expect("ALTER SESSION should stay backend-intercepted");
    let error = result.unwrap_err();
    match error {
        Error::Ora { code, message, .. } => {
            assert_eq!(code, 2097);
            assert!(message.contains("CURRENT_SCHEMA"));
            assert!(message.contains("not supported"));
        }
        other => panic!("unexpected error kind: {other}"),
    }

    let nls = backend
        .session_statement("ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'")
        .await
        .expect("NLS setting should stay backend-intercepted")
        .unwrap();
    assert_eq!(nls, 0);
}

#[tokio::test]
async fn execute_simple_rejects_select_after_draining_it() {
    let backend = open_backend().await;
    let error = backend
        .execute_simple("SELECT 1 FROM dual", &[])
        .await
        .unwrap_err();
    match error {
        Error::Ora { code, message, .. } => {
            assert_eq!(code, 900);
            assert!(message.contains("no affected row count"));
        }
        other => panic!("unexpected error kind: {other}"),
    }
}

#[tokio::test]
async fn returning_into_is_explicitly_deferred_to_dml_support() {
    let backend = open_backend().await;
    let error = backend
        .execute_returning("INSERT INTO bind_test VALUES (1, 1) RETURNING a", &[])
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("trixdb-sql DML does not implement RETURNING"),
        "unexpected error: {error}"
    );
}

/// W1.3 array contract: the TrixDB batch is atomic — a failing row undoes
/// the rows before it — and the error names the zero-based failing row.
#[tokio::test]
async fn batch_failure_is_atomic_with_row_index() {
    let backend = open_backend().await;
    backend
        .execute_ddl(
            "CREATE TABLE atomic_batch (id NUMBER PRIMARY KEY, v NUMBER)",
            &[],
        )
        .await
        .unwrap();
    backend.execute_simple("COMMIT", &[]).await.ok();

    // Three rows: rows 0 and 2 insert id 1 twice — row 2 violates the
    // primary key. The batch must undo rows 0 and 1 as well.
    let rows = vec![
        vec![
            BindValue::Number("1".into()),
            BindValue::Number("10".into()),
        ],
        vec![
            BindValue::Number("2".into()),
            BindValue::Number("20".into()),
        ],
        vec![
            BindValue::Number("1".into()),
            BindValue::Number("30".into()),
        ],
    ];
    let outcome = backend
        .execute_batch("INSERT INTO atomic_batch VALUES (:1, :2)", &rows)
        .await;
    let error = outcome.expect_err("duplicate key in row 2 must fail the batch");
    let rendered = error.to_string();
    assert!(
        rendered.contains("batch row 2"),
        "error must carry the zero-based failing row index: {rendered}"
    );

    // Atomicity: NOTHING applied — not even rows 0 and 1. Commit first so
    // the count reflects final state regardless of transaction visibility.
    backend.execute_simple("COMMIT", &[]).await.ok();
    let count = fetch_single_number(&backend, "SELECT COUNT(*) FROM atomic_batch").await;
    // Oracle NUMBER wire encoding: 0x80 is zero.
    assert_eq!(
        count.as_deref(),
        Some(&[0x80][..]),
        "atomic batch must undo rows before the failure"
    );
}

/// A clean batch applies every row in one statement contract.
#[tokio::test]
async fn batch_success_applies_all_rows() {
    let backend = open_backend().await;
    backend
        .execute_ddl(
            "CREATE TABLE clean_batch (id NUMBER PRIMARY KEY, v NUMBER)",
            &[],
        )
        .await
        .unwrap();
    backend.execute_simple("COMMIT", &[]).await.ok();
    let rows: Vec<Vec<BindValue>> = (1..=5)
        .map(|i| {
            vec![
                BindValue::Number(i.to_string()),
                BindValue::Number((i * 10).to_string()),
            ]
        })
        .collect();
    let affected = backend
        .execute_batch("INSERT INTO clean_batch VALUES (:1, :2)", &rows)
        .await
        .unwrap();
    assert_eq!(affected, 5);
    backend.execute_simple("COMMIT", &[]).await.ok();
    let count = fetch_single_number(&backend, "SELECT COUNT(*) FROM clean_batch").await;
    // Oracle NUMBER wire encoding of 5.
    assert_eq!(count.as_deref(), Some(&[0xC1, 6][..]));
}

async fn fetch_single_number_typed(
    backend: &Arc<trixdb_server_tns::TrixdbBackend>,
    sql: &str,
) -> Option<Vec<u8>> {
    let mut cursor = backend
        .open_cursor(sql, &[], DescribeCaps::LENIENT)
        .await
        .unwrap();
    let rows = cursor.next_batch(10).await.unwrap();
    assert_eq!(rows.len(), 1);
    rows[0][0].clone()
}

async fn open_typed_backend() -> Arc<trixdb_server_tns::TrixdbBackend> {
    let engine = Engine::in_memory().unwrap();
    TrixdbBackendFactory::new(engine)
        .open_typed(login())
        .await
        .unwrap()
}

async fn typed_backend_with_row(
    initial_a: i64,
    initial_b: i64,
) -> Arc<trixdb_server_tns::TrixdbBackend> {
    let backend = open_typed_backend().await;
    backend
        .execute_ddl("CREATE TABLE bind_test (a NUMBER, b NUMBER)", &[])
        .await
        .unwrap();
    backend
        .execute_simple(
            &format!("INSERT INTO bind_test VALUES ({initial_a}, {initial_b})"),
            &[],
        )
        .await
        .unwrap();
    backend
}

// ---- W2 typed contract parity ----

use tnswire::contract::{BackendSession, CancelToken, Input, Reply, Request, Statement};

fn typed_request<'a>(statement: &'a Statement, input: Input<'a>, auto_commit: bool) -> Request<'a> {
    Request {
        statement,
        input,
        describe: DescribeCaps::LENIENT,
        cancel: CancelToken::new(),
        auto_commit,
    }
}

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
    backend
        .execute_ddl("CREATE TABLE typed_batch (id NUMBER PRIMARY KEY)", &[])
        .await
        .unwrap();
    backend.execute_simple("COMMIT", &[]).await.ok();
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
    backend.execute_simple("COMMIT", &[]).await.ok();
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

//! Release E2 execute_many matrix: failure at the last row, prior user work
//! in explicit transactions, and whole-batch commit under autocommit â€”
//! across both profiles and both backends. Every scenario asserts the batch
//! is all-or-nothing and preexisting user writes survive batch undo.

use crate::support;

use support::{Backend, Fixture, rows};
use trixdb_core::Value;
use trixdb_sql::SessionConfig;

async fn seed(engine: &trixdb_sql::Engine) {
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE bm(id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO bm VALUES(0)", &[]).await.unwrap();
    s.execute("COMMIT", &[]).await.unwrap();
}

fn batch_rows(count: i64, fail_last: bool) -> Vec<Vec<Value>> {
    let mut rows: Vec<Vec<Value>> = (1..=count).map(|i| vec![Value::Int64(i * 10)]).collect();
    if fail_last {
        // Duplicate the seed primary key in the last row: the batch fails.
        *rows.last_mut().unwrap() = vec![Value::Int64(0)];
    }
    rows
}

#[tokio::test]
async fn batch_failure_at_last_row_undoes_everything() {
    for backend in [Backend::Memory, Backend::File] {
        for mysql in [true, false] {
            let fixture = Fixture::new(backend).await;
            seed(&fixture.engine).await;
            let config = if mysql {
                SessionConfig::mysql()
            } else {
                SessionConfig::oracle()
            };
            let mut m = fixture.engine.session(config);
            let prepared = m.prepare("INSERT INTO bm VALUES(?)").await.unwrap();
            let outcome = m.execute_many(&prepared, &batch_rows(4, true)).await;
            let failure = outcome.expect_err("last-row failure must surface");
            assert_eq!(failure.row, 3, "failure must carry the failing row index");
            // Autocommit mode discards the whole transaction; explicit mode
            // ends it here so nothing from the batch can linger either way.
            m.execute("ROLLBACK", &[]).await.unwrap();
            let mut observer = fixture.engine.session(SessionConfig::oracle());
            observer.execute("COMMIT", &[]).await.unwrap();
            let visible = rows(
                observer
                    .execute("SELECT id FROM bm ORDER BY id", &[])
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(
                visible,
                vec![vec![Value::Int64(0)]],
                "{backend:?} mysql={mysql}: failed batch must leave no partial rows"
            );
        }
    }
}

#[tokio::test]
async fn batch_failure_preserves_prior_user_work() {
    for backend in [Backend::Memory, Backend::File] {
        let fixture = Fixture::new(backend).await;
        seed(&fixture.engine).await;
        let mut m = fixture.engine.session(SessionConfig::oracle());
        // Prior user work in the same open transaction.
        m.execute("INSERT INTO bm VALUES(90)", &[]).await.unwrap();
        let prepared = m.prepare("INSERT INTO bm VALUES(?)").await.unwrap();
        let outcome = m.execute_many(&prepared, &batch_rows(3, true)).await;
        outcome.expect_err("last-row failure must surface");
        // The batch frame undoes only batch rows; committing finalizes the
        // prior user insert but never any batch row.
        m.execute("COMMIT", &[]).await.unwrap();
        let mut observer = fixture.engine.session(SessionConfig::oracle());
        observer.execute("COMMIT", &[]).await.unwrap();
        let visible = rows(
            observer
                .execute("SELECT id FROM bm ORDER BY id", &[])
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            visible,
            vec![vec![Value::Int64(0)], vec![Value::Int64(90)]],
            "{backend:?}: prior user work survives, batch rows never appear"
        );
    }
}

#[tokio::test]
async fn batch_success_commits_once_under_autocommit() {
    for backend in [Backend::Memory, Backend::File] {
        let fixture = Fixture::new(backend).await;
        seed(&fixture.engine).await;
        let mut m = fixture.engine.session(SessionConfig::mysql());
        let prepared = m.prepare("INSERT INTO bm VALUES(?)").await.unwrap();
        m.execute_many(&prepared, &batch_rows(3, false))
            .await
            .expect("batch without faults commits");
        let mut observer = fixture.engine.session(SessionConfig::oracle());
        observer.execute("COMMIT", &[]).await.unwrap();
        let visible = rows(
            observer
                .execute("SELECT id FROM bm ORDER BY id", &[])
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            visible,
            vec![
                vec![Value::Int64(0)],
                vec![Value::Int64(10)],
                vec![Value::Int64(20)],
                vec![Value::Int64(30)],
            ],
            "{backend:?}: successful autocommit batch must be visible whole"
        );
    }
}

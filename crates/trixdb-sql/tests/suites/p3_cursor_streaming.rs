//! P3.1.3 streaming cursors: the operator tree owns a frozen read position â€”
//! rows a cursor has yet to produce are immune to same-session mutation,
//! own-transaction commits, and other sessions' commits. Fetch budgets never
//! drop or duplicate a row.

use trixdb_core::Value;
use trixdb_sql::prepared::Outcome;
use trixdb_sql::{Engine, SessionConfig};

async fn fixture() -> trixdb_sql::Session {
    fixture_with_engine().await.1
}

async fn fixture_with_engine() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE s (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let insert = session
        .prepare("INSERT INTO s (id, v) VALUES (?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=200)
        .map(|i| vec![Value::Int64(i), Value::Int64(i * 10)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    (engine, session)
}

fn int_rows(rows: Vec<trixdb_core::Row>) -> Vec<(i64, i64)> {
    rows.into_iter()
        .map(|row| {
            let Value::Int64(a) = row.values[0] else {
                panic!()
            };
            let Value::Int64(b) = row.values[1] else {
                panic!()
            };
            (a, b)
        })
        .collect()
}

async fn open_cursor(session: &mut trixdb_sql::Session) -> trixdb_sql::prepared::QueryCursor {
    // `id + 1 > 0` is always true but not a simple-path conjunct: the query
    // must plan through the generic pipeline, which is what streams. The
    // cancellation test is the canary â€” a materialized cursor can never
    // error at fetch time, so its passing proves streaming engagement.
    let stmt = session
        .prepare("SELECT id, v FROM s WHERE id + 1 > 0 ORDER BY id")
        .await
        .unwrap();
    let execution = session.execute_prepared(&stmt, &[]).await.unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("expected rows")
    };
    cursor
}

fn expected_rows() -> Vec<(i64, i64)> {
    (1..=200i64).map(|i| (i, i * 10)).collect()
}

#[tokio::test]
async fn streaming_cursor_returns_all_rows_in_order() {
    let mut session = fixture().await;
    let mut cursor = open_cursor(&mut session).await;
    let mut all = Vec::new();
    loop {
        let batch = cursor.fetch(50, 1 << 20).unwrap();
        if batch.is_empty() {
            break;
        }
        all.extend(int_rows(batch));
    }
    assert_eq!(all, expected_rows());
}

#[tokio::test]
async fn cursor_ignores_same_session_mutation_after_open() {
    let mut session = fixture().await;
    let mut cursor = open_cursor(&mut session).await;
    // First page, then mutate heavily: update values, delete rows, insert
    // new ones â€” committed AND uncommitted.
    let first = cursor.fetch(10, 1 << 20).unwrap();
    assert_eq!(int_rows(first), expected_rows()[..10]);
    session
        .execute("UPDATE s SET v = 99999 WHERE id <= 150", &[])
        .await
        .unwrap();
    session
        .execute("DELETE FROM s WHERE id > 150", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO s (id, v) VALUES (201, 2010)", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let mut rest = Vec::new();
    loop {
        let batch = cursor.fetch(50, 1 << 20).unwrap();
        if batch.is_empty() {
            break;
        }
        rest.extend(int_rows(batch));
    }
    assert_eq!(
        rest,
        expected_rows()[10..],
        "rows after the first page must be exactly as captured at execute"
    );
}

#[tokio::test]
async fn cursor_ignores_other_session_commits() {
    let (engine, mut session) = fixture_with_engine().await;
    let mut other = engine.session(SessionConfig::oracle());
    let mut cursor = open_cursor(&mut session).await;
    let first = cursor.fetch(10, 1 << 20).unwrap();
    assert_eq!(int_rows(first), expected_rows()[..10]);
    other
        .execute("UPDATE s SET v = 0 WHERE id > 10", &[])
        .await
        .unwrap();
    other.execute("COMMIT", &[]).await.unwrap();
    let mut rest = Vec::new();
    loop {
        let batch = cursor.fetch(50, 1 << 20).unwrap();
        if batch.is_empty() {
            break;
        }
        rest.extend(int_rows(batch));
    }
    assert_eq!(rest, expected_rows()[10..]);
}

#[tokio::test]
async fn fetch_row_budgets_concatenate_to_full_stream() {
    let mut session = fixture().await;
    for size in [1usize, 2, 127, 128, 129, 1000] {
        let mut cursor = open_cursor(&mut session).await;
        let mut all = Vec::new();
        loop {
            let batch = cursor.fetch(size, 1 << 20).unwrap();
            if batch.is_empty() {
                break;
            }
            assert!(batch.len() <= size);
            all.extend(int_rows(batch));
            if all.len() >= 200 {
                // drain check: a final fetch must be empty
                assert!(cursor.fetch(size, 1 << 20).unwrap().is_empty());
                break;
            }
        }
        assert_eq!(all, expected_rows(), "row budget {size}");
        drop(cursor);
    }
}

#[tokio::test]
async fn fetch_byte_budgets_never_drop_or_duplicate_rows() {
    let mut session = fixture().await;
    // Each row: two i64 values = 16 bytes by the budget accounting.
    // 24-byte budget admits exactly one row per fetch; 8 admits none.
    let mut cursor = open_cursor(&mut session).await;
    let mut all = Vec::new();
    for _ in 0..500 {
        let batch = cursor.fetch(1000, 24).unwrap();
        if batch.is_empty() {
            break;
        }
        all.extend(int_rows(batch));
    }
    assert_eq!(all, expected_rows(), "one-row-per-fetch byte budget");
    drop(cursor);

    // Tiny budget: the first row does not fit â€” spec P3.1.4 demands the
    // stream still make progress, so the row emits ALONE as a one-row
    // batch rather than starving. Every row still arrives exactly once.
    let mut cursor = open_cursor(&mut session).await;
    let mut all = Vec::new();
    let mut lone_batches = 0usize;
    for _ in 0..500 {
        let batch = cursor.fetch(1000, 4).unwrap();
        if batch.is_empty() {
            break;
        }
        assert_eq!(batch.len(), 1, "oversized rows emit alone");
        lone_batches += 1;
        all.extend(int_rows(batch));
    }
    assert_eq!(lone_batches, 200, "every row is its own batch");
    assert_eq!(all, expected_rows(), "no row dropped or duplicated");
}

#[tokio::test]
async fn fetch_zero_rows_is_a_caller_error() {
    let mut session = fixture().await;
    let mut cursor = open_cursor(&mut session).await;
    let result = cursor.fetch(0, 1 << 20);
    assert!(result.is_err(), "zero-row fetch is a caller error");
    // The error consumes nothing: the stream is intact.
    let batch = cursor.fetch(3, 1 << 20).unwrap();
    assert_eq!(int_rows(batch), expected_rows()[..3]);
}

#[tokio::test]
async fn oversized_wide_row_emits_alone_mid_stream() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE w (id NUMBER PRIMARY KEY, blob VARCHAR2(4000))",
            &[],
        )
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let wide = "x".repeat(2000);
    for i in 1..=5i64 {
        let blob = if i == 3 {
            wide.clone()
        } else {
            "ab".to_string()
        };
        session
            .execute(
                &format!("INSERT INTO w (id, blob) VALUES ({i}, '{blob}')"),
                &[],
            )
            .await
            .unwrap();
    }
    session.execute("COMMIT", &[]).await.unwrap();
    let stmt = session
        .prepare("SELECT id, blob FROM w WHERE id + 1 > 0 ORDER BY id")
        .await
        .unwrap();
    let execution = session.execute_prepared(&stmt, &[]).await.unwrap();
    let Outcome::Rows(mut cursor) = execution.outcome else {
        panic!()
    };
    // Budget 100 bytes: narrow rows (8+2 bytes) pack several per batch, but
    // the 2000-byte row must arrive as a batch of exactly one.
    let mut all = Vec::new();
    let mut saw_lone_wide = false;
    for _ in 0..100 {
        let batch = cursor.fetch(1000, 100).unwrap();
        if batch.is_empty() {
            break;
        }
        if batch.len() == 1
            && let Value::Varchar(text) = &batch[0].values[1]
            && text.len() == 2000
        {
            saw_lone_wide = true;
        }
        all.extend(batch);
    }
    assert_eq!(all.len(), 5);
    assert!(saw_lone_wide, "the wide row was emitted as a lone batch");
}

#[tokio::test]
async fn cursor_close_and_drop_release_without_error() {
    let mut session = fixture().await;
    let cursor = open_cursor(&mut session).await;
    cursor.close().unwrap();
    // A partially consumed cursor drops cleanly mid-stream.
    let mut cursor = open_cursor(&mut session).await;
    let _ = cursor.fetch(5, 1 << 20).unwrap();
    drop(cursor);
    // Session remains fully usable.
    let result = session
        .execute("SELECT COUNT(*) FROM s", &[])
        .await
        .unwrap();
    let trixdb_sql::Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap()[0].values[0], Value::Int64(200));
}

#[tokio::test]
async fn streaming_matches_one_shot_execution_content() {
    let mut session = fixture().await;
    // One-shot embedded execution materializes internally â€” the content must
    // be identical to the streaming cursor's.
    let trixdb_sql::Outcome::Rows(rows) = session
        .execute("SELECT id, v FROM s ORDER BY id", &[])
        .await
        .unwrap().outcome
    else {
        panic!()
    };
    let one_shot = int_rows(rows.into_rows().unwrap());
    assert_eq!(one_shot, expected_rows());
}

#[tokio::test]
async fn cursor_survives_rollback_of_later_work() {
    let mut session = fixture().await;
    let mut cursor = open_cursor(&mut session).await;
    let first = cursor.fetch(10, 1 << 20).unwrap();
    assert_eq!(int_rows(first), expected_rows()[..10]);
    // Mutate and roll back â€” the cursor's frozen position is unaffected.
    session
        .execute("DELETE FROM s WHERE id > 10", &[])
        .await
        .unwrap();
    session.execute("ROLLBACK", &[]).await.unwrap();
    let mut rest = Vec::new();
    loop {
        let batch = cursor.fetch(50, 1 << 20).unwrap();
        if batch.is_empty() {
            break;
        }
        rest.extend(int_rows(batch));
    }
    assert_eq!(rest, expected_rows()[10..]);
    // The table itself must be intact after the rollback too.
    let trixdb_sql::Outcome::Rows(rows) = session
        .execute("SELECT COUNT(*) FROM s", &[])
        .await
        .unwrap().outcome
    else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap()[0].values[0], Value::Int64(200));
}

#[tokio::test]
async fn streaming_desc_order_matches_and_survives_mutation() {
    let mut session = fixture().await;
    session
        .execute("UPDATE s SET v = 1 WHERE id > 150", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let stmt = session
        .prepare("SELECT id, v FROM s WHERE id + 1 > 0 ORDER BY id DESC")
        .await
        .unwrap();
    let execution = session.execute_prepared(&stmt, &[]).await.unwrap();
    let Outcome::Rows(mut cursor) = execution.outcome else {
        panic!()
    };
    let first = cursor.fetch(7, 1 << 20).unwrap();
    assert_eq!(int_rows(first)[0], (200, 1));
    // Mutate the rows the DESC scan has not reached yet.
    session
        .execute("UPDATE s SET v = 424242 WHERE id <= 100", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let mut rest = Vec::new();
    loop {
        let batch = cursor.fetch(13, 1 << 20).unwrap();
        if batch.is_empty() {
            break;
        }
        rest.extend(int_rows(batch));
    }
    let mut expected: Vec<(i64, i64)> = (1..=200i64)
        .rev()
        .map(|i| (i, if i > 150 { 1 } else { i * 10 }))
        .collect();
    let consumed = expected.split_off(7);
    assert_eq!(rest, consumed, "desc stream frozen at open");
}

#[tokio::test]
async fn streaming_join_matches_hash_and_survives_mutation() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE ja (id NUMBER PRIMARY KEY, av NUMBER)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE jb (id NUMBER PRIMARY KEY, bv NUMBER)", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    for i in 1..=300i64 {
        session
            .execute(
                &format!("INSERT INTO ja (id, av) VALUES ({i}, {})", i * 2),
                &[],
            )
            .await
            .unwrap();
        session
            .execute(
                &format!("INSERT INTO jb (id, bv) VALUES ({i}, {})", i * 3),
                &[],
            )
            .await
            .unwrap();
    }
    session.execute("COMMIT", &[]).await.unwrap();
    let stmt = session
        .prepare("SELECT ja.id, av, bv FROM ja JOIN jb ON ja.id = jb.id ORDER BY ja.id")
        .await
        .unwrap();
    let execution = session.execute_prepared(&stmt, &[]).await.unwrap();
    let Outcome::Rows(mut cursor) = execution.outcome else {
        panic!()
    };
    let first = cursor.fetch(20, 1 << 20).unwrap();
    assert_eq!(first.len(), 20);
    // Mutate the right table mid-stream.
    session
        .execute("DELETE FROM jb WHERE id > 20", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let mut all: Vec<(i64, i64, i64)> = first
        .into_iter()
        .map(|row| {
            let Value::Int64(a) = row.values[0] else {
                panic!()
            };
            let Value::Int64(b) = row.values[1] else {
                panic!()
            };
            let Value::Int64(c) = row.values[2] else {
                panic!()
            };
            (a, b, c)
        })
        .collect();
    loop {
        let batch = cursor.fetch(37, 1 << 20).unwrap();
        if batch.is_empty() {
            break;
        }
        all.extend(batch.into_iter().map(|row| {
            let Value::Int64(a) = row.values[0] else {
                panic!()
            };
            let Value::Int64(b) = row.values[1] else {
                panic!()
            };
            let Value::Int64(c) = row.values[2] else {
                panic!()
            };
            (a, b, c)
        }));
    }
    assert_eq!(all.len(), 300, "join stream complete despite mutation");
    for (idx, (a, b, c)) in all.iter().enumerate() {
        let i = idx as i64 + 1;
        assert_eq!((*a, *b, *c), (i, i * 2, i * 3));
    }
}

#[tokio::test]
async fn cancellation_surfaces_at_fetch_time() {
    let mut session = fixture().await;
    // Grow the table well past the 256-row cancellation poll cadence.
    let insert = session
        .prepare("INSERT INTO s (id, v) VALUES (?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (201..=3000)
        .map(|i| vec![Value::Int64(i), Value::Int64(i * 10)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let mut cursor = open_cursor(&mut session).await;
    let first = cursor.fetch(5, 1 << 20).unwrap();
    assert_eq!(first.len(), 5);
    let handle = session.cancellation();
    handle.cancel();
    let result = cursor.fetch(1000, 1 << 20);
    assert!(
        result.is_err(),
        "cancelled cursor errors at fetch, not execute"
    );
}

#[tokio::test]
async fn concurrent_streaming_cursors_independent() {
    let mut session = fixture().await;
    let mut cursor_a = open_cursor(&mut session).await;
    let mut cursor_b = open_cursor(&mut session).await;
    // Interleave fetches: each cursor owns independent operator state.
    let a1 = cursor_a.fetch(10, 1 << 20).unwrap();
    let b1 = cursor_b.fetch(50, 1 << 20).unwrap();
    assert_eq!(int_rows(a1), expected_rows()[..10]);
    assert_eq!(int_rows(b1), expected_rows()[..50]);
    // Mutate after the second cursor opened â€” only the first sees history.
    session
        .execute("DELETE FROM s WHERE id <= 100", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let mut rest_a = Vec::new();
    loop {
        let batch = cursor_a.fetch(40, 1 << 20).unwrap();
        if batch.is_empty() {
            break;
        }
        rest_a.extend(int_rows(batch));
    }
    assert_eq!(rest_a, expected_rows()[10..]);
    let mut rest_b = Vec::new();
    loop {
        let batch = cursor_b.fetch(40, 1 << 20).unwrap();
        if batch.is_empty() {
            break;
        }
        rest_b.extend(int_rows(batch));
    }
    assert_eq!(rest_b, expected_rows()[50..]);
}

#[tokio::test]
async fn simple_eligible_unbounded_scan_streams_too() {
    // `SELECT bare cols ORDER BY pk` is simple-path eligible â€” and unbounded.
    // Streaming execution must not materialize it (the memory hole): the
    // cancellation-at-fetch canary proves the generic streaming pipeline
    // engaged, and mutation immunity proves cursor ownership.
    let mut session = fixture().await;
    let insert = session
        .prepare("INSERT INTO s (id, v) VALUES (?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (201..=3000)
        .map(|i| vec![Value::Int64(i), Value::Int64(i * 10)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();

    let outcome = session
        .execute("SELECT id, v FROM s ORDER BY id", &[])
        .await
        .unwrap();
    let trixdb_sql::prepared::Outcome::Rows(mut cursor) = outcome.outcome else {
        panic!("expected rows")
    };
    let first = cursor.fetch(5, 1 << 20).unwrap();
    assert_eq!(first.len(), 5);

    // Mutation immunity: rows not yet produced freeze at execute.
    session
        .execute("UPDATE s SET v = 0 WHERE id > 5", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let batch = cursor.fetch(10, 1 << 20).unwrap();
    assert_eq!(
        batch.iter().map(|r| &r.values[1]).collect::<Vec<_>>(),
        (6..=15i64)
            .map(|i| { Box::leak(Box::new(Value::Int64(i * 10))) as &Value })
            .collect::<Vec<_>>()
            .as_slice(),
        "frozen values survive the update"
    );

    // Cancellation reaches the stream â€” impossible for a materialized
    // cursor, proving streaming engagement.
    drop(cursor);
    let outcome = session
        .execute("SELECT id, v FROM s ORDER BY id", &[])
        .await
        .unwrap();
    let trixdb_sql::prepared::Outcome::Rows(mut cursor) = outcome.outcome else {
        panic!()
    };
    let _ = cursor.fetch(5, 1 << 20).unwrap();
    session.cancellation().cancel();
    assert!(cursor.fetch(1000, 1 << 20).is_err());
}

#[tokio::test]
async fn streaming_small_scan_content_exact() {
    let mut session = fixture().await;
    let outcome = session
        .execute("SELECT id, v FROM s ORDER BY id", &[])
        .await
        .unwrap();
    let trixdb_sql::prepared::Outcome::Rows(mut cursor) = outcome.outcome else {
        panic!()
    };
    let mut all = Vec::new();
    loop {
        let batch = cursor.fetch(64, 1 << 20).unwrap();
        if batch.is_empty() {
            break;
        }
        all.extend(int_rows(batch));
    }
    assert_eq!(all, expected_rows());
}

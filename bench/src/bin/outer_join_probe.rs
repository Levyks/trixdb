//! Baseline: outer-join shapes the legacy scan-restriction path optimized.
//! Small left, large indexed right — LEFT JOIN semantics.
use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    for (left_rows, right_rows) in [(10i64, 50_000i64), (500, 50_000)] {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE ol (id NUMBER PRIMARY KEY, k NUMBER)", &[])
            .unwrap();
        session
            .execute("CREATE TABLE orr (id NUMBER PRIMARY KEY, v NUMBER)", &[])
            .unwrap();
        let l = session
            .prepare("INSERT INTO ol (id, k) VALUES (?, ?)")
            .unwrap();
        session
            .execute_many(
                &l,
                &(1..=left_rows)
                    .map(|i| vec![Value::Int64(i), Value::Int64(i * 3)])
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        let r = session
            .prepare("INSERT INTO orr (id, v) VALUES (?, ?)")
            .unwrap();
        session
            .execute_many(
                &r,
                &(1..=right_rows)
                    .map(|i| vec![Value::Int64(i), Value::Int64(i)])
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        session.commit().unwrap();

        for sql in [
            "SELECT COUNT(*) FROM ol LEFT JOIN orr ON orr.id = ol.k",
            "SELECT COUNT(*) FROM ol JOIN orr ON orr.id = ol.k",
        ] {
            // warmup
            let mut cursor = session.query(sql, &[]).unwrap();
            while cursor.next_row().unwrap().is_some() {}
            let start = Instant::now();
            let mut total = 0i64;
            for _ in 0..20 {
                let mut cursor = session.query(sql, &[]).unwrap();
                while let Some(row) = cursor.next_row().unwrap() {
                    total += match row.values[0] {
                        Value::Int64(v) => v,
                        _ => 0,
                    };
                }
            }
            let elapsed = start.elapsed() / 20;
            println!(
                "left={left_rows} right={right_rows} {:70} {:>9.1?}",
                &sql[..60.min(sql.len())],
                elapsed
            );
            assert!(total > 0);
        }
    }
}

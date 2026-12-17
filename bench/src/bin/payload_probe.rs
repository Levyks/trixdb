//! Does payload size expose copy costs in the commit path? Commits of small
//! vs large values on both backends — if large values cost little more than
//! small ones, the apply-path copies are not a live target.
use std::time::Instant;

#[tokio::main]
async fn main() {
    for size in [16usize, 4096] {
        for backend in ["memory", "redb"] {
            let dir = tempfile::tempdir().unwrap();
            let db = if backend == "memory" {
                trixdb::Database::in_memory().unwrap()
            } else {
                trixdb::Database::open(dir.path().join("t.redb")).unwrap()
            };
            let mut session = db.session().unwrap();
            session
                .execute(
                    "CREATE TABLE payload_t(id NUMBER PRIMARY KEY, v VARCHAR(5000))",
                    &[],
                )
                .unwrap();
            let value = "x".repeat(size);
            // Warm.
            for i in 0..50i64 {
                session
                    .execute(
                        &format!(
                            "INSERT INTO payload_t VALUES({i}, '{}')",
                            &value[..size.min(100)]
                        ),
                        &[],
                    )
                    .unwrap();
            }
            session.execute("COMMIT", &[]).unwrap();
            let start = Instant::now();
            let n = 200i64;
            for i in 50..50 + n {
                session
                    .execute(
                        &format!("INSERT INTO payload_t VALUES({i}, '{value}')"),
                        &[],
                    )
                    .unwrap();
                session.execute("COMMIT", &[]).unwrap();
            }
            let elapsed = start.elapsed();
            println!(
                "{backend} value_len={size}: {:.1}us/commit",
                elapsed.as_micros() as f64 / n as f64
            );
        }
    }
}

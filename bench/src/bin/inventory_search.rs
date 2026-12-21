//! Inventory search with the simulator's nullable installation names.
use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

fn run(s: &mut Session, sql: &str, term: &str) -> Vec<Vec<Value>> {
    let binds = vec![Value::Varchar(term.into()); sql.matches('?').count()];
    let Outcome::Rows(cursor) = s.execute(sql, &binds).unwrap().outcome else {
        panic!("expected rows")
    };
    cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect()
}

fn main() {
    let n: i64 = std::env::args().nth(1).map_or(3400, |v| v.parse().unwrap());
    let db = Engine::in_memory().unwrap();
    let mut s = db.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE meters (id VARCHAR(32) PRIMARY KEY, asset_no VARCHAR(40), data_id VARCHAR(32), meter_no VARCHAR(40), model VARCHAR(40), role VARCHAR(20))",
        "CREATE TABLE installations (data_id VARCHAR(32) PRIMARY KEY, consumer_name VARCHAR(100))",
    ] {
        s.execute(sql, &[]).unwrap();
    }
    let m = s
        .prepare("INSERT INTO meters VALUES (?,?,?,?,?,?)")
        .unwrap();
    let i = s.prepare("INSERT INTO installations VALUES (?,?)").unwrap();
    for start in (0..n).step_by(1000) {
        let ids = start..(start + 1000).min(n);
        let meters: Vec<_> = ids
            .clone()
            .map(|x| {
                vec![
                    Value::Varchar(format!("s{x}")),
                    Value::Varchar(format!("SCALE-{x}")),
                    Value::Varchar(format!("ds{x}")),
                    Value::Null,
                    Value::Null,
                    Value::Varchar("STANDALONE".into()),
                ]
            })
            .collect();
        let installations: Vec<_> = ids
            .map(|x| vec![Value::Varchar(format!("ds{x}")), Value::Null])
            .collect();
        s.execute_many(&m, &meters).unwrap();
        s.execute_many(&i, &installations).unwrap();
        s.commit().unwrap();
    }
    // jOOQ's MySQL containsIgnoreCase rendering escapes the pattern this way.
    let pattern = "CONCAT('%', REPLACE(REPLACE(REPLACE(LOWER(?), '!', '!!'), '%', '!%'), '_', '!_'), '%') ESCAPE '!'";
    let likes = "(LOWER(asset_no) LIKE ? OR LOWER(id) LIKE ? OR LOWER(data_id) LIKE ? OR LOWER(meter_no) LIKE ? OR LOWER(model) LIKE ?)".replace('?', pattern);
    let sub = format!(
        "data_id IN (SELECT data_id FROM installations WHERE LOWER(consumer_name) LIKE {pattern})"
    );
    for term in ["absent", "SCALE-12"] {
        for (label, predicate) in [
            ("outer", likes.to_string()),
            ("or_in", format!("({likes} OR {sub})")),
        ] {
            for (kind, sql) in [
                (
                    "count",
                    format!("SELECT COUNT(*) FROM meters WHERE role='STANDALONE' AND {predicate}"),
                ),
                (
                    "page",
                    format!(
                        "SELECT id FROM meters WHERE role='STANDALONE' AND {predicate} ORDER BY asset_no,id LIMIT 50"
                    ),
                ),
            ] {
                let expected = run(&mut s, &sql, term);
                let matches = (0..n)
                    .filter(|id| format!("SCALE-{id}").contains(term))
                    .count();
                if kind == "count" {
                    assert_eq!(expected, vec![vec![Value::Int64(matches as i64)]]);
                } else {
                    assert_eq!(expected.len(), matches.min(50));
                }
                let mut ms = Vec::new();
                for _ in 0..5 {
                    let start = Instant::now();
                    assert_eq!(run(&mut s, &sql, term), expected);
                    ms.push(start.elapsed().as_secs_f64() * 1000.0);
                }
                ms.sort_by(f64::total_cmp);
                println!(
                    "n={n} term={term} {label} {kind} rows={} p50_ms={:.3}",
                    expected.len(),
                    ms[2]
                );
            }
        }
    }
}

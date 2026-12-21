use std::time::Instant;
use trixdb::{Database, SessionConfig, Value};

const DAY: i64 = 86_400_000_000;
const START: i64 = 1_793_404_800_000_000;

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let backend = args.first().map(String::as_str).unwrap_or("memory");
    let meters: usize = args.get(1).map(|s| s.parse().unwrap()).unwrap_or(200);
    let days: usize = args.get(2).map(|s| s.parse().unwrap()).unwrap_or(30);
    assert!(meters > 0 && days > 0);
    let dir = tempfile::tempdir().unwrap();
    let db = match backend {
        "memory" => Database::in_memory(),
        "file" => Database::open(dir.path().join("sim.trix")),
        _ => panic!("backend must be memory or file"),
    }
    .unwrap();
    let mut config = SessionConfig::mysql();
    config.autocommit = false;
    let mut s = db.session_with(config).unwrap();
    s.execute("CREATE TABLE energy (data_id VARCHAR(32) NOT NULL, tv DATETIME NOT NULL, receive_time DATETIME, fa DECIMAL(30,10), fa_interval DECIMAL(30,10), PRIMARY KEY(data_id,tv)) PARTITION BY RANGE COLUMNS(tv) INTERVAL 1 MONTH", &[]).unwrap();
    let mut statements = std::collections::HashMap::new();
    let mut gen_s = 0.0;
    let mut delete_s = 0.0;
    let mut insert_s = 0.0;
    let mut total = 0usize;
    for pass in 0..2 {
        for day in 0..days {
            let t = Instant::now();
            let mut rows = Vec::with_capacity(meters * 96);
            for meter in 0..meters {
                for slot in 0..96 {
                    let tv = START + day as i64 * DAY + slot as i64 * DAY / 96;
                    rows.push([
                        Value::Varchar(format!("B{meter}")),
                        Value::Timestamp(tv),
                        Value::Timestamp(START),
                        Value::Int64((meter + slot) as i64),
                        Value::Int64(slot as i64),
                    ]);
                }
            }
            let generation = t.elapsed().as_secs_f64();
            gen_s += generation;
            let t = Instant::now();
            for ids in (0..meters).collect::<Vec<_>>().chunks(1000) {
                let sql = format!(
                    "DELETE FROM energy WHERE data_id IN ({}) AND tv BETWEEN ? AND ?",
                    vec!["?"; ids.len()].join(",")
                );
                let mut binds: Vec<_> = ids
                    .iter()
                    .map(|id| Value::Varchar(format!("B{id}")))
                    .collect();
                binds.push(Value::Timestamp(START + day as i64 * DAY));
                binds.push(Value::Timestamp(START + (day as i64 + 1) * DAY));
                s.execute(&sql, &binds).unwrap();
            }
            let delete = t.elapsed().as_secs_f64();
            delete_s += delete;
            let t = Instant::now();
            for chunk in rows.chunks(1000) {
                let stmt = statements.entry(chunk.len()).or_insert_with(|| {
                    let sql = format!(
                        "INSERT INTO energy VALUES {}",
                        vec!["(?,?,?,?,?)"; chunk.len()].join(",")
                    );
                    s.prepare(&sql).unwrap()
                });
                let binds: Vec<_> = chunk.iter().flat_map(|r| r.iter().cloned()).collect();
                s.execute_prepared(stmt, &binds).unwrap();
            }
            s.commit().unwrap();
            let insert = t.elapsed().as_secs_f64();
            insert_s += insert;
            total += rows.len();
            println!(
                "pass={pass} day={day} rows={} generation_s={generation:.3} delete_s={delete:.3} insert_commit_s={insert:.3}",
                rows.len()
            );
        }
    }
    let result = s
        .query("SELECT COUNT(*) FROM energy", &[])
        .unwrap()
        .into_rows()
        .unwrap();
    assert_eq!(result[0].values[0], Value::Int64((total / 2) as i64));
    println!(
        "backend={backend} meters={meters} days={days} rows={total} generation_s={gen_s:.3} delete_s={delete_s:.3} insert_commit_s={insert_s:.3} insert_rows_s={:.0}",
        total as f64 / insert_s
    );
}

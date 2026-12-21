use std::time::Instant;
use trixdb::{Database, Session, SessionConfig, Value};

const DAY: i64 = 86_400_000_000;
const START: i64 = 1_767_225_600_000_000;

fn generate(meters: usize, day: usize) -> Vec<Vec<Value>> {
    let mut rows = Vec::with_capacity(meters * 193);
    for meter in 0..meters {
        for slot in 0..193 {
            rows.push(vec![
                Value::Int64(meter as i64),
                Value::Timestamp(START + day as i64 * DAY + (slot % 96) as i64 * DAY / 96),
                Value::Int64(slot as i64 / 96),
                Value::Int64((meter * 17 + day * 13 + slot) as i64),
            ]);
        }
    }
    rows
}

fn probe(s: &mut Session, name: &str, sql: &str, binds: &[Value], runs: usize) {
    let run = |s: &mut Session| s.query(sql, binds).unwrap().into_rows().unwrap();
    let expected = run(s);
    let mut times = Vec::new();
    for _ in 0..runs {
        let t = Instant::now();
        let rows = run(s);
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(rows, expected);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "{name} rows={} p50_ms={:.3} p95_ms={:.3}",
        expected.len(),
        times[runs / 2],
        times[(runs * 95 / 100).min(runs - 1)]
    );
}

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
    let mut s = db.session_with(SessionConfig::mysql()).unwrap();
    for sql in [
        "CREATE TABLE readings (meter BIGINT NOT NULL, tv DATETIME NOT NULL, magnitude BIGINT NOT NULL, value BIGINT, PRIMARY KEY(meter,tv,magnitude)) PARTITION BY RANGE COLUMNS(tv) INTERVAL 1 MONTH",
        "CREATE INDEX reading_time ON readings(tv)",
        "CREATE TABLE meters (id BIGINT PRIMARY KEY, name VARCHAR(32))",
        "CREATE TABLE installations (id BIGINT PRIMARY KEY, meter BIGINT)",
        "CREATE INDEX installation_meter ON installations(meter)",
        "CREATE TABLE boxes (id BIGINT PRIMARY KEY, installation BIGINT)",
        "CREATE INDEX box_installation ON boxes(installation)",
    ] {
        s.execute(sql, &[]).unwrap();
    }
    let insert = s
        .prepare("INSERT INTO readings VALUES (?, ?, ?, ?)")
        .unwrap();
    let mut generation = 0.0;
    let mut storage = 0.0;
    let mut deletion = 0.0;
    let mut total = 0usize;
    for day in 0..days {
        let t = Instant::now();
        let rows = generate(meters, day);
        generation += t.elapsed().as_secs_f64();
        let t = Instant::now();
        s.execute_many(&insert, &rows).unwrap();
        s.commit().unwrap();
        let initial = t.elapsed().as_secs_f64();
        storage += initial;
        // Repeat the same day to measure replacement, including durable commit.
        let t = Instant::now();
        s.execute(
            "DELETE FROM readings WHERE tv >= ? AND tv < ?",
            &[
                Value::Timestamp(START + day as i64 * DAY),
                Value::Timestamp(START + (day as i64 + 1) * DAY),
            ],
        )
        .unwrap();
        s.commit().unwrap();
        let delete = t.elapsed().as_secs_f64();
        deletion += delete;
        let t = Instant::now();
        s.execute_many(&insert, &rows).unwrap();
        s.commit().unwrap();
        let replace = t.elapsed().as_secs_f64();
        total += rows.len();
        println!(
            "day={day} rows={} initial_s={initial:.3} delete_s={delete:.3} replace_insert_s={replace:.3}",
            rows.len()
        );
    }
    println!(
        "backend={backend} meters={meters} days={days} rows={total} generation_s={generation:.3} initial_insert_s={storage:.3} delete_s={deletion:.3} initial_rows_s={:.0}",
        total as f64 / storage
    );
    let m = s.prepare("INSERT INTO meters VALUES (?, ?)").unwrap();
    let i = s
        .prepare("INSERT INTO installations VALUES (?, ?)")
        .unwrap();
    let b = s.prepare("INSERT INTO boxes VALUES (?, ?)").unwrap();
    for id in 0..meters as i64 {
        s.execute_prepared(&m, &[Value::Int64(id), Value::Varchar(format!("B{id}"))])
            .unwrap();
        s.execute_prepared(&i, &[Value::Int64(id), Value::Int64(id)])
            .unwrap();
        s.execute_prepared(&b, &[Value::Int64(id), Value::Int64(id)])
            .unwrap();
    }
    s.commit().unwrap();
    probe(
        &mut s,
        "day_count",
        "SELECT COUNT(*) FROM readings WHERE tv >= ? AND tv < ?",
        &[Value::Timestamp(START), Value::Timestamp(START + DAY)],
        10,
    );
    probe(
        &mut s,
        "meter_fetch",
        "SELECT tv, value FROM readings WHERE meter = ? AND tv >= ? AND tv < ? ORDER BY tv, magnitude",
        &[
            Value::Int64(0),
            Value::Timestamp(START),
            Value::Timestamp(START + DAY),
        ],
        50,
    );
    probe(
        &mut s,
        "meter_join",
        "SELECT m.id, i.id, b.id FROM meters m JOIN installations i ON i.meter = m.id LEFT JOIN boxes b ON b.installation = i.id WHERE m.id = ?",
        &[Value::Int64(0)],
        50,
    );
    probe(
        &mut s,
        "listing_total",
        "SELECT COUNT(*) FROM meters",
        &[],
        50,
    );
    probe(
        &mut s,
        "listing",
        "SELECT id, name FROM meters ORDER BY id LIMIT 100",
        &[],
        50,
    );
}

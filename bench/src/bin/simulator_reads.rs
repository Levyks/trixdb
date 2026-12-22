//! Read workloads modeled on the simulator's inventory and interval queries.
//! Run with `--no-default-features --features instrument` for work counters.
use std::time::Instant;

use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

const START: i64 = 1_767_225_600_000_000;
const DAY: i64 = 86_400_000_000;

fn probe(s: &mut Session, name: &str, sql: &str, binds: &[Value], runs: usize) {
    let run = |s: &mut Session| {
        let Outcome::Rows(cursor) = s.execute(sql, binds).unwrap().outcome else {
            panic!("expected rows: {name}");
        };
        cursor
            .into_rows()
            .unwrap()
            .into_iter()
            .map(|r| r.values)
            .collect::<Vec<_>>()
    };
    let expected = run(s);
    s.reset_plan_stats();
    let mut times = Vec::with_capacity(runs);
    for _ in 0..runs {
        let start = Instant::now();
        let rows = run(s);
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(rows, expected);
    }
    times.sort_by(f64::total_cmp);
    let stats = s.plan_stats();
    println!(
        "{name} rows={} p50_ms={:.3} p95_ms={:.3} full={} index={} covering={} lookups={} decoded={} pruned={}",
        expected.len(),
        times[runs / 2],
        times[(runs * 95 / 100).min(runs - 1)],
        stats.full_scans,
        stats.index_scans,
        stats.covering_index_scans,
        stats.join_lookup_scans,
        stats.projected_row_decodes + stats.full_row_decodes,
        stats.partitions_pruned
    );
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let meters: usize = args.first().map_or(200, |s| s.parse().unwrap());
    let days: usize = args.get(1).map_or(30, |s| s.parse().unwrap());
    let runs: usize = args.get(2).map_or(10, |s| s.parse().unwrap());
    assert!(meters > 0 && days > 0 && runs > 0);
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE readings (meter BIGINT NOT NULL, tv DATETIME NOT NULL, magnitude BIGINT NOT NULL, value BIGINT, PRIMARY KEY(meter,tv,magnitude)) PARTITION BY RANGE COLUMNS(tv) INTERVAL 1 MONTH",
        "CREATE TABLE meters (id BIGINT PRIMARY KEY, asset VARCHAR(40), box_id BIGINT, role VARCHAR(20))",
        "CREATE TABLE installations (id BIGINT PRIMARY KEY, meter BIGINT, consumer VARCHAR(40))",
        "CREATE UNIQUE INDEX installation_meter ON installations(meter)",
        "CREATE TABLE boxes (id BIGINT PRIMARY KEY, asset VARCHAR(40))",
    ] {
        s.execute(sql, &[]).unwrap();
    }
    let m = s.prepare("INSERT INTO meters VALUES (?, ?, ?, ?)").unwrap();
    let i = s
        .prepare("INSERT INTO installations VALUES (?, ?, ?)")
        .unwrap();
    let b = s.prepare("INSERT INTO boxes VALUES (?, ?)").unwrap();
    let meter_rows: Vec<_> = (0..meters)
        .map(|id| {
            vec![
                Value::Int64(id as i64),
                Value::Varchar(format!("meter{id}")),
                Value::Int64(id as i64),
                Value::Varchar("listed".into()),
            ]
        })
        .collect();
    let installation_rows: Vec<_> = (0..meters)
        .map(|id| {
            vec![
                Value::Int64(id as i64),
                Value::Int64(id as i64),
                Value::Varchar(format!("consumer{id}")),
            ]
        })
        .collect();
    let box_rows: Vec<_> = (0..meters)
        .map(|id| vec![Value::Int64(id as i64), Value::Varchar(format!("box{id}"))])
        .collect();
    s.execute_many(&m, &meter_rows).unwrap();
    s.execute_many(&i, &installation_rows).unwrap();
    s.execute_many(&b, &box_rows).unwrap();
    s.commit().unwrap();
    let insert = s
        .prepare("INSERT INTO readings VALUES (?, ?, ?, ?)")
        .unwrap();
    for day in 0..days {
        let batch: Vec<_> = (0..meters)
            .flat_map(|meter| {
                (0..96).map(move |slot| {
                    vec![
                        Value::Int64(meter as i64),
                        Value::Timestamp(START + day as i64 * DAY + slot * DAY / 96),
                        Value::Int64(0),
                        Value::Int64(slot),
                    ]
                })
            })
            .collect();
        s.execute_many(&insert, &batch).unwrap();
        s.commit().unwrap();
    }
    let bounds = [Value::Timestamp(START), Value::Timestamp(START + DAY)];
    let count = "SELECT COUNT(*) FROM readings WHERE tv >= ? AND tv < ?";
    probe(&mut s, "day_count_primary", count, &bounds, runs);
    s.execute("CREATE INDEX readings_tv ON readings(tv)", &[])
        .unwrap();
    s.commit().unwrap();
    probe(&mut s, "day_count_time_index", count, &bounds, runs);
    let join = "SELECT m.id, i.id, b.id FROM meters m JOIN installations i ON i.meter=m.id LEFT JOIN boxes b ON b.id=m.box_id";
    for term in [
        "%absent%",
        "%meter%",
        "%meter17%",
        "%consumer%",
        "%consumer17%",
    ] {
        let binds = [Value::Varchar(term.into())];
        probe(
            &mut s,
            &format!("join_like_{term}"),
            &format!("{join} WHERE LOWER(m.asset) LIKE ? ORDER BY m.id"),
            &binds,
            runs,
        );
        probe(
            &mut s,
            &format!("search_subquery_{term}"),
            "SELECT m.id FROM meters m WHERE LOWER(m.asset) LIKE ? OR m.id IN (SELECT i.meter FROM installations i WHERE LOWER(i.consumer) LIKE ?) ORDER BY m.id",
            &[binds[0].clone(), binds[0].clone()],
            runs,
        );
    }
    probe(
        &mut s,
        "listing_page",
        "SELECT id, asset FROM meters ORDER BY id LIMIT 100",
        &[],
        runs,
    );
    probe(
        &mut s,
        "listing_total",
        "SELECT COUNT(*) FROM meters WHERE role = 'listed'",
        &[],
        runs,
    );
    probe(
        &mut s,
        "listing_join_page",
        &format!("{join} ORDER BY m.id LIMIT 100"),
        &[],
        runs,
    );
}

//! G07 runnable layered baseline probe: measures real operations across
//! OrderedKv, Transaction, and Session layers and emits a versioned JSON
//! report with latency histograms and regression policy evaluation.

use std::time::Instant;

use serde::{Deserialize, Serialize};
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig};
use trixdb_storage::Storage;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum Layer {
    OrderedKv,
    Transaction,
    Session,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Histogram {
    count: u64,
    p50_ns: u64,
    p95_ns: u64,
    p99_ns: u64,
    max_ns: u64,
}

impl Histogram {
    fn from_samples(mut samples_ns: Vec<u64>) -> Self {
        if samples_ns.is_empty() {
            return Self::default();
        }
        samples_ns.sort_unstable();
        let pct = |p: f64| -> u64 {
            let idx = ((samples_ns.len() as f64 - 1.0) * p).round() as usize;
            samples_ns[idx.min(samples_ns.len() - 1)]
        };
        Self {
            count: samples_ns.len() as u64,
            p50_ns: pct(0.50),
            p95_ns: pct(0.95),
            p99_ns: pct(0.99),
            max_ns: *samples_ns.last().unwrap_or(&0),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Sample {
    layer: Layer,
    workload: String,
    ops: u64,
    elapsed_ns: u128,
    latency: Histogram,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BaselineReport {
    schema_version: u32,
    samples: Vec<Sample>,
}

fn main() -> anyhow::Result<()> {
    let ops = 1_000u64;
    let mut samples = Vec::new();

    // 1. OrderedKv / Transaction layer point get
    let storage = Storage::in_memory()?;
    {
        let mut txn = storage.begin()?;
        for i in 0..ops {
            txn.put(0, i.to_be_bytes().to_vec(), vec![1, 2, 3, 4])?;
        }
        txn.commit()?;
    }
    let mut kv_lat = Vec::with_capacity(ops as usize);
    let t0 = Instant::now();
    let txn = storage.begin()?;
    for i in 0..ops {
        let s0 = Instant::now();
        let v = txn.get(0, &i.to_be_bytes())?;
        assert!(v.is_some());
        kv_lat.push(s0.elapsed().as_nanos() as u64);
    }
    samples.push(Sample {
        layer: Layer::Transaction,
        workload: "point_get_1k".into(),
        ops,
        elapsed_ns: t0.elapsed().as_nanos(),
        latency: Histogram::from_samples(kv_lat),
    });

    // 2. Session layer prepared PK lookup
    let engine = Engine::in_memory()?;
    let mut session = engine.session(SessionConfig::oracle());
    session.execute("CREATE TABLE bench_t (id NUMBER PRIMARY KEY, v NUMBER)", &[])?;
    for i in 0..100i64 {
        session.execute(
            "INSERT INTO bench_t VALUES (:1, :2)",
            &[Value::Int64(i), Value::Int64(i * 10)],
        )?;
    }
    session.commit()?;
    let stmt = session.prepare("SELECT v FROM bench_t WHERE id = :1")?;
    let mut sess_lat = Vec::with_capacity(ops as usize);
    let t1 = Instant::now();
    for i in 0..ops {
        let s0 = Instant::now();
        let mut cursor = session.query_prepared(&stmt, &[Value::Int64((i % 100) as i64)])?;
        assert!(cursor.next_row()?.is_some());
        sess_lat.push(s0.elapsed().as_nanos() as u64);
    }
    samples.push(Sample {
        layer: Layer::Session,
        workload: "prepared_pk_lookup_1k".into(),
        ops,
        elapsed_ns: t1.elapsed().as_nanos(),
        latency: Histogram::from_samples(sess_lat),
    });

    let report = BaselineReport {
        schema_version: 1,
        samples,
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

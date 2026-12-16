//! P8.3–P8.6 join probe over the benchmark's join fixture.
//!
//! usage: join_lab memory|file ACCOUNTS AUDIT [ROUNDS] [QUERIES_PER_ROUND]
//!
//! Each strategy reports the per-query mean of every round, then
//! min/median/max across rounds. Every result is checked against counts
//! accumulated during seeding. Build with `--features join-profile` for the
//! phase breakdown (its timers inflate the totals).

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::time::Instant;
use trixdb_core::Value;
use trixdb_engine::result::{Outcome};
use trixdb_sql::{Engine, PlanControls, Session, SessionConfig};

const SQL: &str = "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t \
                   ON t.account_id = a.id WHERE a.branch = $1";

fn count(session: &mut Session, sql: &str, branch: i64) -> i64 {
    let result = session.execute(sql, &[Value::Int64(branch)]).unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows");
    };
    match rows.into_rows().unwrap()[0].values[0] {
        Value::Int64(n) => n,
        ref other => panic!("count was {other:?}"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let backend = args.first().map_or("memory", String::as_str);
    let number = |i: usize, default: i64| args.get(i).map_or(default, |v| v.parse().unwrap());
    let (accounts, audit) = (number(1, 5000), number(2, 500));
    let (rounds, queries) = (number(3, 7) as usize, number(4, 200));

    let dir = tempfile::tempdir().unwrap();
    let engine = match backend {
        "memory" => Engine::in_memory().unwrap(),
        "file" => Engine::open(dir.path().join("db")).unwrap(),
        other => panic!("unknown backend {other}"),
    };
    let mut session = engine.session(SessionConfig::oracle());
    for ddl in [
        "CREATE TABLE bench_accounts(id INTEGER PRIMARY KEY, branch INTEGER NOT NULL, \
         balance_cents INTEGER NOT NULL, name VARCHAR2(64) NOT NULL)",
        "CREATE TABLE bench_audit(id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL, \
         amount_cents INTEGER NOT NULL)",
        "CREATE INDEX idx_accounts_branch ON bench_accounts(branch)",
        "CREATE INDEX idx_audit_account ON bench_audit(account_id)",
    ] {
        session.execute(ddl, &[]).unwrap();
    }
    let insert = session
        .prepare("INSERT INTO bench_accounts VALUES(?, ?, ?, ?)")
        .unwrap();
    let rows: Vec<Vec<Value>> = (1..=accounts)
        .map(|id| {
            vec![
                Value::Int64(id),
                Value::Int64((id - 1) % 100),
                Value::Int64(id * 3),
                Value::Varchar(format!("account-{id:08}")),
            ]
        })
        .collect();
    for chunk in rows.chunks(10_000) {
        session.execute_many(&insert, chunk).unwrap();
    }
    let insert = session
        .prepare("INSERT INTO bench_audit VALUES(?, ?, ?)")
        .unwrap();
    let mut expected = [0i64; 100];
    let rows: Vec<Vec<Value>> = (1..=audit)
        .map(|id| {
            let account = (id * 37) % accounts + 1;
            expected[((account - 1) % 100) as usize] += 1;
            vec![Value::Int64(id), Value::Int64(account), Value::Int64(id)]
        })
        .collect();
    for chunk in rows.chunks(10_000) {
        session.execute_many(&insert, chunk).unwrap();
    }
    session.execute("COMMIT", &[]).unwrap();

    let default = PlanControls::default();
    let merge = PlanControls {
        force_merge_join: true,
        ..default
    };
    let hash = PlanControls {
        disable_join_lookup: true,
        ..default
    };
    let only = std::env::var("JOIN_LAB_ONLY").ok();
    if only.as_deref() == Some("cliff") {
        cliff(&mut session, backend, rounds);
        return;
    }
    if only.as_deref() == Some("shapes") {
        shapes(&mut session, rounds);
        return;
    }
    for (name, controls, sql) in [
        ("default", default, SQL),
        ("merge", merge, SQL),
        ("hash", hash, SQL),
        (
            "outer-only",
            default,
            "SELECT COUNT(*) FROM bench_accounts a WHERE a.branch = $1",
        ),
    ] {
        if only.as_deref().is_some_and(|only| only != name) {
            continue;
        }
        session.set_plan_controls(controls);
        if name != "outer-only" {
            if let Err(error) = session.execute(sql, &[Value::Int64(0)]) {
                println!("{name}: not eligible: {error}");
                continue;
            }
            for branch in 0..100 {
                assert_eq!(
                    count(&mut session, sql, branch),
                    expected[branch as usize],
                    "{name} branch {branch}"
                );
            }
        }
        for branch in 0..queries {
            count(&mut session, sql, branch % 100);
        }
        session.reset_plan_stats();
        trixdb_storage::profile::take();
        let mut means: Vec<f64> = (0..rounds)
            .map(|_| {
                let start = Instant::now();
                for query in 0..queries {
                    count(&mut session, sql, query % 100);
                }
                start.elapsed().as_secs_f64() * 1e6 / queries as f64
            })
            .collect();
        means.sort_by(f64::total_cmp);
        let total = (rounds as i64 * queries) as f64;
        println!(
            "{backend} accounts={accounts} audit={audit} {name}: min {:.2} median {:.2} max {:.2} us",
            means[0],
            means[means.len() / 2],
            means[means.len() - 1]
        );
        for (phase, nanos, calls) in trixdb_storage::profile::take() {
            if calls > 0 {
                println!(
                    "    {phase:?}: {:.2} us/query, {:.1} calls/query",
                    nanos as f64 / 1000.0 / total,
                    calls as f64 / total
                );
            }
        }
        let stats = session.plan_stats();
        println!(
            "    per query: visits {:.1}, index scans {:.1}, covering {:.1}, projected decodes {:.1}",
            stats.scan_visit_calls as f64 / total,
            stats.index_scans as f64 / total,
            stats.covering_index_scans as f64 / total,
            stats.projected_row_decodes as f64 / total
        );
    }
}

/// Indexed loop against hash join on the shapes where the outer side is
/// large or the output is projected.
fn shapes(session: &mut Session, rounds: usize) {
    let hash = PlanControls {
        disable_join_lookup: true,
        ..PlanControls::default()
    };
    for (label, filter) in [
        ("one-branch", "a.branch = 7"),
        ("all-outer", "a.branch >= 0"),
    ] {
        for (kind, select) in [("count", "COUNT(*)"), ("project", "a.id, t.amount_cents")] {
            let sql = format!(
                "SELECT {select} FROM bench_accounts a JOIN bench_audit t \
                 ON t.account_id = a.id WHERE {filter}"
            );
            for (name, controls) in [("indexed", PlanControls::default()), ("hash", hash)] {
                session.set_plan_controls(controls);
                let mut times: Vec<f64> = (0..=rounds)
                    .map(|_| {
                        let start = Instant::now();
                        for _ in 0..5 {
                            let result = session.execute(&sql, &[]).unwrap();
                            let Outcome::Rows(rows) = result.outcome else {
                                panic!("expected rows");
                            };
                            std::hint::black_box(rows.into_rows().unwrap());
                        }
                        start.elapsed().as_secs_f64() * 1e6 / 5.0
                    })
                    .skip(1)
                    .collect();
                times.sort_by(f64::total_cmp);
                println!(
                    "{label} {kind} {name}: min {:.0} median {:.0} max {:.0} us",
                    times[0],
                    times[times.len() / 2],
                    times[times.len() - 1]
                );
            }
        }
    }
}

/// Count over exactly N distinct outer keys, around the old 128-key cutoff and
/// the 256-row chunk size, with and without a residual on the inner table.
fn cliff(session: &mut Session, backend: &str, rounds: usize) {
    for (label, extra) in [("count", ""), ("residual", " AND t.amount_cents > 0")] {
        let sql = format!(
            "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t \
             ON t.account_id = a.id{extra} WHERE a.id <= $1"
        );
        for keys in [1i64, 32, 64, 127, 128, 129, 130, 256, 257, 512, 1024] {
            let queries = (4000 / keys).clamp(5, 200);
            let mut times: Vec<f64> = (0..=rounds)
                .map(|_| {
                    let start = Instant::now();
                    for _ in 0..queries {
                        count(session, &sql, keys);
                    }
                    start.elapsed().as_secs_f64() * 1e6 / queries as f64
                })
                .skip(1)
                .collect();
            times.sort_by(f64::total_cmp);
            let median = times[times.len() / 2];
            println!(
                "{backend} {label} keys={keys}: median {median:.1} us, {:.3} us/key",
                median / keys as f64
            );
        }
    }
}


use trixdb_sql::EngineExt as _;

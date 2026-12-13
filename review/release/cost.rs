use std::time::Instant;
use trixdb_core::Value::{self, Int64, Varchar};
use trixdb_sql::{Engine, ExecResult, PlanControls, Session, SessionConfig, StreamingOutcome};
use trixdb_storage::{Transaction, Visit, key_codec as codec};

const JOIN: &str = "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = $1";
const PAGE: &str = "SELECT a.id FROM bench_accounts a JOIN bench_audit t ON t.account_id=a.id FETCH FIRST 1 ROWS ONLY";
fn id(i: u64) -> i64 {
    let mut x = (i + 0x33).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    (x % 5000 + 1) as i64
}
// Deliberately specialized to this exact two-index schema. The left
// suffix after the branch value is the encoded integer account ID.
fn covered(tx: &Transaction, lp: &[u8], rp: &[u8], branch: i64) -> i64 {
    let mut lo = lp.to_vec();
    lo.extend(codec::encode_key_component(&Int64(branch), false));
    let hi = codec::prefix_successor(&lo).unwrap();
    let mut right = rp.to_vec();
    let mut count = 0;
    tx.scan_visit(0, &lo, &hi, &mut |k, _| {
        right.truncate(rp.len());
        right.extend_from_slice(&k[lo.len()..]);
        let end = codec::prefix_successor(&right).unwrap();
        tx.scan_visit(0, &right, &end, &mut |_, _| {
            count += 1;
            Ok(Visit::Continue)
        })?;
        Ok(Visit::Continue)
    })
    .unwrap();
    count
}
async fn check(s: &mut Session, b: i64, want: i64) {
    let ExecResult::Rows(r) = s.execute(JOIN, &[Int64(b)]).await.unwrap() else {
        panic!()
    };
    let rows = r.into_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].values, [Int64(want)]);
}
async fn run(e: &Engine) {
    let mut s = e.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE bench_accounts(id INTEGER PRIMARY KEY,branch INTEGER NOT NULL,balance_cents INTEGER NOT NULL,name TEXT NOT NULL)",
        "CREATE TABLE bench_audit(id INTEGER PRIMARY KEY,account_id INTEGER NOT NULL,amount_cents INTEGER NOT NULL)",
        "CREATE INDEX by_branch ON bench_accounts(branch)",
        "CREATE INDEX by_account ON bench_audit(account_id)",
    ] {
        s.execute(sql, &[]).await.unwrap();
    }
    let insert = s
        .prepare("INSERT INTO bench_accounts VALUES(?,?,?,?)")
        .await
        .unwrap();
    let data: Vec<Vec<Value>> = (1..=5000)
        .map(|i| {
            vec![
                Int64(i),
                Int64(i % 100),
                Int64(10000 + (i * 37) % 50000),
                Varchar(format!("account-{i:08}-benchmark-key")),
            ]
        })
        .collect();
    for batch in data.chunks(100) {
        s.execute_many(&insert, batch).await.unwrap();
        s.commit().await.unwrap();
    }
    let mut counts = [0i64; 100];
    for i in 0..500 {
        let k = id(i);
        counts[(k % 100) as usize] += 1;
        s.execute(
            "INSERT INTO bench_audit VALUES(:1,:2,:3)",
            &[Int64(i as i64 + 1), Int64(k), Int64(i as i64 + 1)],
        )
        .await
        .unwrap();
    }
    s.commit().await.unwrap();
    let prefix = |idx| {
        let (t, i) = e.catalog().find_index("DEFAULT", idx).unwrap();
        codec::index_prefix(t.id, i.id)
    };
    let lp = prefix("BY_BRANCH");
    let rp = prefix("BY_ACCOUNT");
    let tx = e.storage().begin().unwrap();
    let mut hash = e.session(SessionConfig::oracle());
    hash.set_plan_controls(PlanControls {
        disable_join_lookup: true,
        ..Default::default()
    });
    for (tag, session) in [("default", &mut s), ("disabled", &mut hash)] {
        session.reset_plan_stats();
        check(session, 0, counts[0]).await;
        println!(
            "{tag} branch0 count={} counters {:?}",
            counts[0],
            session.plan_stats()
        );
    }
    s.reset_plan_stats();
    let StreamingOutcome::Rows(mut c) = s.execute_streaming(PAGE, &[]).await.unwrap() else {
        panic!()
    };
    println!("before FETCH {:?}", s.plan_stats());
    assert_eq!(c.fetch(1, 512).unwrap().len(), 1);
    println!("after FETCH {:?}", s.plan_stats());
    drop(c);
    for round in 0..8 {
        for mode in [round % 3, (round + 1) % 3, (round + 2) % 3] {
            let n = if mode == 2 { 5000 } else { 500 };
            let start = Instant::now();
            for i in 0..n {
                let b = i % 100;
                let want = counts[b];
                match mode {
                    0 => check(&mut s, b as i64, want).await,
                    1 => check(&mut hash, b as i64, want).await,
                    _ => assert_eq!(covered(&tx, &lp, &rp, b as i64), want),
                }
            }
            println!(
                "round={round} {} us/query {:.3}",
                ["default", "disabled", "covering-KV"][mode],
                start.elapsed().as_secs_f64() * 1e6 / n as f64
            );
        }
    }
    s.rollback().await.unwrap();
    for n in [0, 100, 1000, 5000] {
        let args: Vec<_> = (1..=n)
            .map(|i| {
                vec![
                    Int64(i + 5000),
                    Int64(0),
                    Int64(0),
                    Varchar(format!("test{i}")),
                ]
            })
            .collect();
        s.execute_many(&insert, &args).await.unwrap();
        let mut times = vec![];
        for _ in 0..41 {
            let now = Instant::now();
            assert!(matches!(
                s.execute(
                    "UPDATE bench_accounts SET balance_cents=balance_cents+1 WHERE id=1",
                    &[]
                )
                .await
                .unwrap(),
                ExecResult::Affected(1)
            ));
            times.push(now.elapsed().as_nanos());
        }
        times.sort_unstable();
        println!(
            "uncommitted inserts {n} point UPDATE median us {:.2}",
            times[20] as f64 / 1000.
        );
        s.rollback().await.unwrap();
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() {
    println!("memory");
    run(&Engine::in_memory().unwrap()).await;
    let dir = tempfile::tempdir().unwrap();
    println!("file");
    run(&Engine::open(dir.path()).unwrap()).await;
}

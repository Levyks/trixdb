"""Run isolated, workload-specific experiments for f29545a. Run with Python from the repo root."""
import json
from probes import cargo, stage

lab = stage("review-write-")
bench = lab / "bench"
db = lab / "crates/trixdb-sql/src"

def patch(file, old, new):
    s = file.read_text(encoding="utf8")
    assert s.count(old) == 1, old
    file.write_text(s.replace(old, new), encoding="utf8")


main = bench / "src/main.rs"
engines = bench / "src/engines.rs"
# Keep the same SQL and transaction boundaries. Correct the ID domain in both engines.
for salt in ["11", "33", "44"]:
    old = f"pick_id(operation, config.rows, 0x{salt}) as i64"
    patch(main, old, f"{old} + 1")
patch(engines, "synchronous = NORMAL", "synchronous = FULL")
patch(engines, "synchronous=NORMAL", "synchronous=FULL")
patch(main, "    engine.checkpoint()?;\n    drop(engine);", """    engine.checkpoint()?;
    engine.verify(config.rows,config.write_ops)?;
    drop(engine);""")
patch(engines, "    fn setup(&mut self) -> Result<()>;", """    fn setup(&mut self) -> Result<()>;
    fn verify(&mut self,_rows:usize,_ops:usize)->Result<()> {Ok(())}""")
patch(engines, "impl BenchEngine for TrixdbEngine {", """impl BenchEngine for TrixdbEngine {
    fn verify(&mut self,rows:usize,ops:usize)->Result<()> {
        use trixdb::Value::{Int64 as I,Varchar as V};
        let mut balances=super::generate_rows(rows);
        let mut audits=vec![];
        for op in 0..ops {
            let a=super::pick_id(op,rows,0x33);
            let mut b=super::pick_id(op,rows,0x44);
            if a==b {b=(b+1)%rows;}
            let amount=(op%997+1) as i64;
            balances[a].balance_cents+=amount;
            balances[b].balance_cents-=amount;
            audits.push(vec![I(op as i64+1),I(a as i64+1),I(amount)]);
        }
        let accounts=balances.into_iter().map(|a|vec![I(a.id),I(a.branch),I(a.balance_cents),V(a.name)]).collect::<Vec<_>>();
        self.commit()?;
        for (sql,expected) in [
            ("SELECT id,branch,balance_cents,name FROM bench_accounts ORDER BY id",accounts),
            ("SELECT id,account_id,amount_cents FROM bench_audit ORDER BY id",audits)
        ] {
            let trixdb::ExecResult::Rows(actual)=self.execute(sql,&[])? else {panic!()};
            let actual=actual.into_rows();
            assert_eq!(actual.len(),expected.len());
            for (row,want) in actual.into_iter().zip(expected){assert_eq!(row.values,want);}
        }
        Ok(())
    }""")
# Instrument only when asked. Counters are per process, reset between workloads.
with (db/"lib.rs").open("a",encoding="utf8") as f:
    f.write("""
pub mod review {
    use std::sync::{LazyLock,atomic::{AtomicU64, Ordering::Relaxed}};
    pub static MODE: LazyLock<String>=LazyLock::new(||std::env::var("REVIEW").unwrap_or_default());
    static NS:[AtomicU64;10]=[const{AtomicU64::new(0)};10];
    pub fn start()->Option<std::time::Instant>{MODE.contains('p').then(std::time::Instant::now)}
    pub fn end(i:usize,t:Option<std::time::Instant>){
        if let Some(t)=t{NS[i].fetch_add(t.elapsed().as_nanos() as u64,Relaxed);}
    }
    pub fn reset()->Vec<u64>{NS.iter().map(|v|v.swap(0,Relaxed)).collect()}
}
""")
patch(main,"    let seconds = elapsed",'''    eprintln!("ns {workload} {} {:?}",elapsed.as_nanos(),trixdb::sql::review::reset());
    let seconds = elapsed''')
patch(main,"    let out = vec![\n        bench_bulk_insert", '''    trixdb::sql::review::reset();
    let out = vec![
        bench_bulk_insert''')
# P removes the synthetic secondary PK index in this fresh unpartitioned integer schema.
patch(db/"ddl.rs","    if has_user_pk {","    if has_user_pk && !crate::review::MODE.contains('P') {")
dml=db/"dml.rs"
# U restricts a non-key-only UPDATE to one physical row overwrite.
patch(dml,"        let target_partition =",'''        if crate::review::MODE.contains('U') && table.partition.is_none()
            && assignments.iter().all(|(i,_)| !table.primary_key.contains(i)
                && !table.indexes.iter().any(|idx|idx.columns.iter().any(|c|c.column_idx==*i))) {
            txn.put(located.partition,located.key,trixdb_storage::key_codec::encode_row(&new_values)?);
            affected+=1;
            continue;
        }
        let target_partition =''')
def span(file, start, end, i):
    patch(file,start,"let clock=crate::review::start();\n"+start)
    patch(file,end,end+f"\ncrate::review::end({i},clock);")
span(dml,"    if insert.ignore","insert, target_columns.len())?;",0)
span(dml,"        let row = prepare_insert_row(","&table, &row).await?;",1)
span(dml,"        write_row_and_indexes_visible(txn, catalog, &table, partition.id, &row)?;", "txn, catalog, &table, partition.id, &row)?;",2)
patch(dml,"    if update.from.is_some()", "    let clock=crate::review::start();\n    if update.from.is_some()")
patch(dml,"    for located in rows {\n        let original", "    crate::review::end(3,clock);\n    for located in rows {\n        let original")
span(dml,"        delete_row_and_indexes(\n            txn,", "target_partition.id, &new_values)?;",4)
span(db/"session.rs","        let statements = split_statements(sql)?;","        let result = {\n            let txn = self.txn.as_mut().expect(\"transaction ensured\");",5)
span(db/"session.rs","            txn.commit().await?;", "            txn.commit().await?;",6)
span(db/"planner.rs","        let rows = if ctx.explain_only {","        let mut scan_schema = scope.column_meta(true);",7)
span(db/"simple_plan.rs","    let predicate = instantiate_predicate(", "        Some(&plan.needed_columns),\n    )?;",8)
span(db/"executor.rs","        let mut groups: Vec<(Vec<Value>, Row, Vec<AggState>)>","        let _ = row_count;",9)


def run(name, mode, engines, *args):
    dest = lab / (name + ".json")
    command = ["run", "--release", "--locked", "--", "--engines", engines, "--out", dest, *args]
    cargo(lab, name, bench, command, mode)
    report = json.loads(dest.read_text())
    assert not report["failures"] and len(report["results"]) == 7 * len(engines.split(","))
    return [(r["rows_returned"], r["checksum"]) for r in report["results"]]


mem = "trixdb-memory"
long = ["--point-ops", 50000, "--scan-ops", 1000, "--join-ops", 1000,
        "--write-ops", 3000, "--aggregate-ops", 50]
reference = None
for i in range(5):
    modes = ["", "P", "U", "PU"]
    for mode in modes[i % 4:] + modes[:i % 4]:
        got = run(f"ab{i}{mode}", mode, mem, *long)
        if reference is None:
            reference = got
        assert got == reference
    got = run(f"sqlite{i}", "", "sqlite-memory", *long)
    assert got == reference
    got = run(f"full{i}", "", "trixdb-file,sqlite-file")
    assert got[:7] == got[7:]
for i in range(3):
    got = run(f"profile{i}", "p", mem, *long)
    assert got == reference
    for rows in [12800, 12900]:
        run(f"cliff{i}-{rows}", "", mem, "--rows", rows, "--write-ops", 5000, "--join-ops", 300)

"""Run from TrixDB root. Scratch builds under target only. For revision 5435a02."""
import sys
import tempfile
import subprocess
import shutil
from pathlib import Path
from tree_change import patch_tree

here = Path(__file__).resolve().parent
root = here.parents[1]
out = root / "target/shipcheck"
out.mkdir(exist_ok=True, parents=True)
lab = Path(tempfile.mkdtemp(dir=out, prefix="join-"))
print(lab, flush=True)
build = lab / "build"


def stage(tag):
    work = lab / tag
    work.mkdir()
    shutil.copytree(root / "crates", work / "crates")
    shutil.copy(root / "Cargo.lock", work)
    toml = (root / "Cargo.toml").read_text().replace('"../tnswire"', '"../../../../../tnswire"').replace('"../mysqlwire"', '"../../../../../mysqlwire"')
    (work / "Cargo.toml").write_text(toml)
    src = work / "crates/trixdb-storage/src"
    if tag == "candidate":
        patch_tree(src)
        kv = src / "kv.rs"
        s = kv.read_text(encoding="utf8")
        assert s.count("partition.txn.open_table(KV_TABLE)") == 4
        s = s.replace("    txn: redb::ReadTransaction,",
                      "    table: redb::ReadOnlyTable<&'static [u8], &'static [u8]>,")
        s = s.replace("partition.txn.open_table(KV_TABLE).map_err(storage_error)?", "&partition.table")
        s = s.replace("RedbSnapshotPartition {\n                    txn,",
                      "RedbSnapshotPartition {\n                    table: txn.open_table(KV_TABLE).map_err(storage_error)?,")
        kv.write_text(s, encoding="utf8")
        txn = src / "txn.rs"
        s = txn.read_text(encoding="utf8")
        ix = s.index("    let start_key =", s.index("pub(crate) fn merged_scan_visit("))
        s = s[:ix] + """    if write_buf.is_empty() {
        return snapshot.as_ref().unwrap().visit(partition, start, end, visitor);
    }
""" + s[ix:]
        txn.write_text(s, encoding="utf8")
    bench = work / "bench"
    bench.mkdir()
    shutil.copy(root / "bench/Cargo.lock", bench)
    manifest = (root / "bench/Cargo.toml").read_text(encoding="utf8")
    manifest = manifest[:manifest.index("duckdb =")] + manifest[manifest.index("rusqlite ="):manifest.index("turso =")]
    manifest += '\n[[bin]]\nname="trixdb-bench"\npath="main.rs"\n'
    (bench / "Cargo.toml").write_text(manifest, encoding="utf8")
    eng = (root / "bench/src/engines.rs").read_text(encoding="utf8")
    setup = eng[eng.index("const CREATE_ACCOUNTS:"):eng.index("const EXPORT_ACCOUNTS_SQL")]
    s = (here / "cost.rs").read_text(encoding="utf8")
    s = s[:s.index("    let mut hash =")] + """
    for round in 0..8 {
        for mode in [round % 3, (round + 1) % 3, (round + 2) % 3] {
            let n = if mode == 0 { 500 } else { 2000 };
            let start = Instant::now();
            for i in 0..n {
                let b = i % 100;
                let want = counts[b];
                match mode {
                    0 => check(&mut s, b as i64, want).await,
                    1 => assert_eq!(covered(&tx, &lp, &rp, b as i64), want),
                    _ => assert_eq!(ordered(&tx, &lp, &rp, b as i64), want),
                }
            }
            println!("{backend},{audit_n},{round},{},{:.3}", ["SQL", "seek", "merge"][mode],
                     start.elapsed().as_secs_f64() * 1e6 / n as f64);
        }
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() {
    sqlite_plan();
    for audit_n in [500, 5000] {
        run(&Engine::in_memory().unwrap(), "memory", audit_n).await;
        let dir = tempfile::tempdir().unwrap();
        run(&Engine::open(dir.path()).unwrap(), "file", audit_n).await;
    }
}
""" + setup + (here / "join_kernel.rs").read_text(encoding="utf8")
    s = s.replace("async fn run(e: &Engine)", "async fn run(e: &Engine, backend: &str, audit_n: u64)")
    s = s.replace("for i in 0..500 {", "for i in 0..audit_n {")
    s = s.replace("PlanControls, ", "").replace(", StreamingOutcome", "")
    s = "".join(line for line in s.splitlines(True) if not line.startswith("const PAGE:"))
    (bench / "main.rs").write_text(s, encoding="utf8")
    return bench


def cargo(bench, action, *args, **kwargs):
    subprocess.run([sys.executable, "-B", "review/roadmap/check.py", "root", "600",
                    action, "--manifest-path", bench / "Cargo.toml", "--target-dir", build,
                    "--release", "--offline", *args], check=True, cwd=root, **kwargs)


for tag in ("stock", "candidate"):
    bench = stage(tag)
    cargo(bench, "build")
    with (out / f"join-{tag}.txt").open("w") as log:
        cargo(bench, "run", "--locked", stdout=log)
    if tag == "candidate":
        with (lab / "tests.log").open("w") as log:
            cargo(bench.parent, "test", "--locked", "-p", "trixdb-storage",
                  "--features", "fault-injection", stdout=log, stderr=subprocess.STDOUT)

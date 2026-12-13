"""Run the v2 benchmark with only TrixDB and SQLite. SQLite uses WAL FULL.
Writes only within target/shipcheck and OS temp. Run alone, outside of a build."""
import json
import csv
import shutil
import subprocess
import sys
from pathlib import Path

root = Path(__file__).resolve().parents[2]
out = root / "target/shipcheck"
lab = out / "compare"
lab.mkdir(exist_ok=True, parents=True)
bench = root / "bench"
src = (bench / "src/engines.rs").read_text(encoding="utf8")
src = src.split("// ---------- GlueSQL")[0] + "\npub fn available_engines() -> &'static [&'static str] {\n    &[\"trixdb-file\", \"trixdb-memory\", \"sqlite-file\", \"sqlite-memory\"]\n}\n\npub fn create_engine(" + src.split("pub fn create_engine(")[1].split('        "gluesql-redb" =>')[0] + '        _ => anyhow::bail!("unexpected engine"),\n    }\n}\n'
assert src.count("PRAGMA synchronous = NORMAL") == 1
src = src.replace("synchronous = NORMAL","synchronous = FULL").replace("synchronous=NORMAL","synchronous=FULL")
(lab / "engines.rs").write_text(src, encoding="utf8")
shutil.copy(bench / "src/main.rs", lab / "main.rs")
shutil.copy(bench / "Cargo.lock", lab / "Cargo.lock")
manifest = (bench / "Cargo.toml").read_text(encoding="utf8")
manifest = manifest[:manifest.index("duckdb =")] + manifest[manifest.index("rusqlite ="):manifest.index("turso =")]
manifest = manifest.replace("../crates/", "../../../crates/") + '\n[[bin]]\nname="trixdb-bench"\npath="main.rs"\n'
(lab / "Cargo.toml").write_text(manifest,encoding="utf8")
def cargo(*args):
    subprocess.run([sys.executable,"-B","review/roadmap/check.py","root","600",args[0],"--offline","--release","--manifest-path",lab/"Cargo.toml","--target-dir",out/"build",*args[1:]], cwd=root,check=True)
cargo("build")
engines = ["trixdb-memory","sqlite-memory","trixdb-file","sqlite-file"]
with (out / "pairs.csv").open("w", newline="") as f:
    w = csv.writer(f)
    w.writerow(["pair","engine","workload","mean_us","p95_us","ops_per_sec","checksum"])
    for i in range(8):
        dest = lab / f"pair{i}.json"
        cargo("run","--locked","--","--engines",",".join(engines),"--point-ops","10000","--scan-ops","500","--aggregate-ops","50","--join-ops","2000","--out",dest)
        data = json.loads(dest.read_text())
        assert not data["failures"] and not data["checksum_mismatches"] and len(data["results"])==28
        if i:
            for r in data["results"]:
                w.writerow([i,r["engine"],r["workload"],r["mean_us_per_operation"],r["p95_us_per_operation"],r["ops_per_sec"],r["checksum"]])
        engines.reverse()

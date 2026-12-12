"""Compare the original memory map with a throwaway paged version."""
import json
import shutil
from probes import cargo, here, root, stage

lab = stage("review-pages-")
kv = lab / "crates/trixdb-storage/src/kv.rs"
s = kv.read_text(encoding="utf8")
old = "type MemoryPartition = BTreeMap<Vec<u8>, Vec<u8>>;"
assert s.count(old) == 1
s = s.replace(old, (here / "pages.rs").read_text(encoding="utf8"))
s = s.replace("partitions.insert(0, Arc::new(BTreeMap::new()))",
              "partitions.insert(0, Arc::new(MemoryPartition::default()))")
kv.write_text(s, encoding="utf8")
bench = lab / "bench"
example = bench / "examples/page_sweep"
example.mkdir()
shutil.copy(bench / "src/main.rs", example)
shutil.copy(bench / "src/engines.rs", example)

cargo(lab, "tests", lab, ["test", "--locked", "-p", "trixdb-storage", "-p", "trixdb-sql"])
release = ["run", "--locked", "--release"]
cargo(lab, "load", bench, release + ["--example", "review_load"])
reference = None
for i in range(7):
    for kind in (["stock", "page"] if i % 2 == 0 else ["page", "stock"]):
        name = f"pair-{kind}{i}"
        out = lab / (name + ".json")
        args = release + (["--example", "page_sweep"] if kind == "page" else [])
        args += ["--", "--engines", "trixdb-memory", "--out", out,
                 "--scan-ops", 1000, "--join-ops", 1000, "--aggregate-ops", 50]
        cargo(lab, name, bench if kind == "page" else root / "bench", args)
        report = json.loads(out.read_text())
        assert not report["failures"] and len(report["results"]) == 7
        got = [(r["rows_returned"], r["checksum"]) for r in report["results"]]
        if reference is None:
            reference = got
        assert got == reference

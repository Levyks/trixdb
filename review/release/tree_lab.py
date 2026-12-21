"""Exploratory RAM-only diff. Run compare.py first. Never edits crates/."""
from pathlib import Path
from tree_change import patch_tree
import subprocess, tempfile, sys, shutil, csv, json
root=Path(__file__).resolve().parents[2]
out=root/"target/shipcheck"
tmp=Path(tempfile.mkdtemp(dir=out,prefix="tree-"))
print(tmp,flush=True)
shutil.copytree(root/"crates",tmp/"crates")
shutil.copy(root/"Cargo.lock",tmp)
(tmp/"Cargo.toml").write_text((root/"Cargo.toml").read_text().replace('"../tnswire"', '"../../../../tnswire"').replace('"../mysqlwire"', '"../../../../mysqlwire"'))
variant=tmp/"bench"
variant.mkdir()
control=out/"compare"
for name in ["Cargo.lock","main.rs","engines.rs"]:
    shutil.copy(control/name,variant)
(variant/"Cargo.toml").write_text((control/"Cargo.toml").read_text().replace('../../../crates/','../crates/'))
src=tmp/"crates/trixdb-storage/src"
patch_tree(src)
def cargo(folder,*args):
    build=out/"build" if folder==control else tmp/"build"
    subprocess.run([sys.executable,"-B","review/roadmap/check.py","root","600",args[0],"--release","--offline","--locked","--manifest-path",folder/"Cargo.toml","--target-dir",build,*args[1:]],cwd=root,check=True)
cargo(variant,"build")
cargo(tmp,"test","-p","trixdb-storage","-p","trixdb-sql")
with (out/"tree.csv").open("w",newline="") as stream:
    wr=csv.writer(stream)
    wr.writerow(["pair","variant","workload","mean_us","ops_per_sec","checksum"])
    for i in range(8):
        pair=[control,variant]
        if i%2: pair.reverse()
        expected=None
        for folder in pair:
            name="stock" if folder==control else "tree"
            dest=tmp/f"{name}{i}.json"
            cargo(folder,"run","--","--engines","trixdb-memory","--point-ops","10000","--scan-ops","500","--aggregate-ops","50","--join-ops","2000","--out",dest)
            report=json.loads(dest.read_text())
            assert not report["failures"] and len(report["results"])==7
            got=[(r["workload"], r["checksum"], r["rows_returned"]) for r in report["results"]]
            assert expected is None or expected==got
            expected=got
            if i:
                for r in report["results"]:
                    wr.writerow([i,name,r["workload"],r["mean_us_per_operation"],r["ops_per_sec"],r["checksum"]])

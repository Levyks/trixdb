"""Run the inherited Microsoft EF Core non-query tests against both dialects."""
import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
import xml.etree.ElementTree as ET
from collections import Counter
from uuid import uuid4

parser = argparse.ArgumentParser()
parser.add_argument("--native-path", required=True, type=Path)
parser.add_argument("--results", required=True, type=Path)
parser.add_argument("--extra", action="store_true", help="Run model builder, graph updates and field mapping fixtures")
args = parser.parse_args()
project = Path(__file__).resolve().parent
native = args.native_path.resolve(strict=True)
label = "extra" if args.extra else "nonquery"
results = args.results.resolve() / (label + "-" + uuid4().hex)
results.mkdir(parents=True)
print(f"Results: {results}", flush=True)
if args.extra:
    names = ["TrixModelBuilderSuites", "TrixGenericModelBuilderSuites"]
    for file in ("GraphUpdateSuites.cs", "FieldMappingSuites.cs"):
        names += re.findall(r"public class (\w+TrixTest)\b", (project / file).read_text(encoding="utf-8"))
else:
    names = re.findall(r"public class (\w+TrixTest)\b", (project / "NonQuerySuites.cs").read_text(encoding="utf-8"))
    names += re.findall(r"public class (\w+TypeTest)\b", (project / "TypeSuites.g.cs").read_text(encoding="utf-8"))
    # The Northwind bulk fixture needs method-level time limits.
    names = [name for name in names if not name.startswith("Northwind")]
assert names and len(names) == len(set(names))
filter_expression = "|".join(
    "FullyQualifiedName~." + name + ("+" if name.endswith("Suites") else ".") for name in names)
subprocess.run(["dotnet", "build", str(project), "-p:NuGetAudit=false", f"-p:TrixDbNativePath={native}"], check=True)
failed = False
for dialect in ("MySql", "Oracle"):
    env = dict(os.environ, TRIXDB_SPEC_DIALECT=dialect)
    trx = results / f"{label}-{dialect}.trx"
    with (results / f"{label}-{dialect}.log").open("w", encoding="utf-8") as log:
        run = subprocess.run(["dotnet", "test", str(project), "--no-build", "--filter", filter_expression,
                              "--logger", f"trx;LogFileName={trx.name}", "--results-directory", str(results)],
                             env=env, stdout=log, stderr=subprocess.STDOUT)
    if not trx.exists():
        print(f"{dialect}: no TRX produced, exit {run.returncode}", file=sys.stderr)
        failed = True
        continue
    ns = {"t": "http://microsoft.com/schemas/VisualStudio/TeamTest/2010"}
    counts = Counter(x.get("outcome") for x in ET.parse(trx).findall(".//t:UnitTestResult", ns))
    print(dialect, dict(counts))
    failed |= run.returncode != 0 or counts["Failed"] != 0 or sum(counts.values()) == 0
sys.exit(1 if failed else 0)

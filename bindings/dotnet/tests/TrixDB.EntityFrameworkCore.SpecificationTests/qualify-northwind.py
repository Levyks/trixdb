"""Run frozen Northwind bulk update tests in isolated, time-limited processes."""
import argparse
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import uuid
import xml.etree.ElementTree as ET

parser = argparse.ArgumentParser()
parser.add_argument("--test-assembly", required=True, type=Path)
parser.add_argument("--output", required=True, type=Path)
parser.add_argument("--timeout", type=int, default=60)
parser.add_argument("--workers", type=int, default=3)
parser.add_argument("--dialect", choices=["MySql", "Oracle"], action="append")
parser.add_argument("--method", action="append", help="Run only this method name; repeat for a focused retry")
args = parser.parse_args()
assembly = args.test_assembly.resolve(strict=True)
native = assembly.parent / "trixdb_ffi.dll"
prefix = "Microsoft.EntityFrameworkCore.BulkUpdates.NorthwindBulkUpdatesTrixTest."
discovery = subprocess.run(
    ["dotnet", "vstest", str(assembly), "/ListTests", "/TestCaseFilter:FullyQualifiedName~" + prefix[:-1]],
    capture_output=True, text=True, encoding="utf-8", errors="replace", check=True)
methods = sorted(set(re.findall(re.escape(prefix) + r"\w+", discovery.stdout)))
if args.method:
    wanted = set(args.method)
    methods = [method for method in methods if method.removeprefix(prefix) in wanted]
    if {method.removeprefix(prefix) for method in methods} != wanted:
        sys.exit("One or more requested methods were not discovered")
if not methods:
    sys.exit("No Northwind bulk update methods discovered")
out = args.output.resolve() / ("northwind-" + uuid.uuid4().hex)
out.mkdir(parents=True)
manifest = {"assembly": str(assembly), "assemblySha256": hashlib.sha256(assembly.read_bytes()).hexdigest(),
            "nativeSha256": hashlib.sha256(native.read_bytes()).hexdigest(), "methods": methods,
            "timeoutSeconds": args.timeout, "workers": args.workers}
(out / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
ns = {"t": "http://microsoft.com/schemas/VisualStudio/TeamTest/2010"}


def run(item):
    dialect, method = item
    directory = out / dialect / method.removeprefix(prefix)
    directory.mkdir(parents=True)
    trx = directory / "result.trx"
    env = dict(os.environ, TRIXDB_SPEC_DIALECT=dialect)
    cmd = ["dotnet", "vstest", str(assembly), "/TestCaseFilter:FullyQualifiedName=" + method,
           "/Logger:trx;LogFileName=result.trx", "/ResultsDirectory:" + str(directory)]
    start = time.monotonic()
    with (directory / "run.log").open("w", encoding="utf-8") as log:
        proc = subprocess.Popen(cmd, env=env, stdout=log, stderr=subprocess.STDOUT,
                                creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0)
        try:
            code = proc.wait(timeout=args.timeout)
            status = "completed" if trx.exists() else "no-results"
        except subprocess.TimeoutExpired:
            if os.name == "nt":
                subprocess.run(["taskkill", "/PID", str(proc.pid), "/T", "/F"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            else:
                proc.kill()
            proc.wait()
            code, status = None, "timeout"
    cases = []
    if trx.exists():
        for result in ET.parse(trx).findall(".//t:UnitTestResult", ns):
            case = {"id": result.get("testId"), "name": result.get("testName"), "outcome": result.get("outcome")}
            message = result.findtext(".//t:Message", "", ns)
            if message:
                case["message"] = message[:1000]
            cases.append(case)
    if status == "completed" and not cases:
        status = "no-results"
    record = {"dialect": dialect, "method": method, "status": status, "exitCode": code,
              "seconds": round(time.monotonic() - start, 2), "cases": cases}
    (directory / "result.json").write_text(json.dumps(record, indent=2), encoding="utf-8")
    return record


items = [(d, m) for d in (args.dialect or ["MySql", "Oracle"]) for m in methods]
records = []
with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
    for record in pool.map(run, items):
        records.append(record)
        print(record["dialect"], record["method"].removeprefix(prefix), record["status"], flush=True)
summary = {"manifest": manifest, "records": records}
(out / "summary.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
print("Results:", out, flush=True)
sys.exit(1 if any(r["status"] != "completed" or any(c["outcome"] == "Failed" for c in r["cases"])
                  for r in records) else 0)

"""Create a compact, loss-aware JSONL ledger from a VSTest TRX file."""
import argparse
import gzip
import json
from pathlib import Path
import xml.etree.ElementTree as ET

parser = argparse.ArgumentParser()
parser.add_argument("trx", type=Path)
parser.add_argument("output", type=Path)
args = parser.parse_args()
ns = {"t": "http://microsoft.com/schemas/VisualStudio/TeamTest/2010"}
root = ET.parse(args.trx)
methods = {
    x.get("id"): x.find("t:TestMethod", ns).get("className")
    for x in root.findall(".//t:UnitTest", ns) if x.find("t:TestMethod", ns) is not None
}
rows = []
for result in root.findall(".//t:UnitTestResult", ns):
    row = {"id": result.get("testId"), "name": result.get("testName"),
           "class": methods.get(result.get("testId")), "outcome": result.get("outcome")}
    if row["outcome"] != "Passed":
        message = result.findtext(".//t:Message", "", ns)
        stack = result.findtext(".//t:StackTrace", "", ns)
        if message:
            row["message"] = message[:1000]
        if stack:
            row["stack"] = "\n".join(stack.splitlines()[:5])
    rows.append(row)
rows.sort(key=lambda x: (x["name"] or "", x["id"] or ""))
with args.output.open("xb") as raw, gzip.GzipFile(fileobj=raw, mode="wb", mtime=0) as stream:
    for row in rows:
        stream.write((json.dumps(row, ensure_ascii=False, separators=(",", ":")) + "\n").encode("utf-8"))
print(f"{len(rows)} results written to {args.output}")

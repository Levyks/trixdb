"""Compare the query-pattern results of two Campaign 3 evidence runs.

    python -B bench/campaign3/compare.py <before dir> <after dir>

Writes <after dir>/summary/vs-<before name>.md: for each backend, dialect and
pattern, p50 latency and allocations per execution before and after, with the
speedup. Memory results use the first memory run of each directory.
"""

import json
import os
import sys

BEFORE, AFTER = sys.argv[1], sys.argv[2]


def samples(root, name):
    path = os.path.join(root, "latency", name)
    if not os.path.exists(path):
        return {}
    with open(path, encoding="utf-8") as f:
        report = json.load(f)
    return {(s["dialect"], s["mode"], s["pattern"]): s for s in report["samples"]}


def us(sample):
    latency = sample.get("latency") or {}
    return latency.get("p50_ns", 0) / 1000


def fmt(value):
    if value >= 1000:
        return f"{value:,.0f}"
    if value >= 10:
        return f"{value:.1f}"
    return f"{value:.2f}"


lines = [
    f"# Query patterns: {os.path.basename(os.path.normpath(AFTER))} against "
    f"{os.path.basename(os.path.normpath(BEFORE))}\n\n",
    "p50 latency in microseconds and allocations per execution, prepared statements. `speedup` is before over "
    "after (above 1 is faster). Patterns that errored in either run are marked.\n",
]
for backend, name in [("memory", "patterns-memory-1.json"), ("file", "patterns-file.json")]:
    before, after = samples(BEFORE, name), samples(AFTER, name)
    if not before or not after:
        continue
    lines.append(f"\n## {backend}\n\n")
    lines.append("| dialect | pattern | before us | after us | speedup | allocs before | allocs after |\n")
    lines.append("|---|---|---|---|---|---|---|\n")
    for key in sorted(after):
        dialect, mode, pattern = key
        if mode != "prepared" or key not in before:
            continue
        a, b = after[key], before[key]
        if a.get("error") or b.get("error"):
            lines.append(f"| {dialect} | {pattern} | error | error | | | |\n")
            continue
        old, new = us(b), us(a)
        speedup = old / new if new else float("nan")
        lines.append(
            f"| {dialect} | {pattern} | {fmt(old)} | {fmt(new)} | {speedup:.2f} | "
            f"{b['allocs_per_op']:,.0f} | {a['allocs_per_op']:,.0f} |\n"
        )
out_dir = os.path.join(AFTER, "summary")
os.makedirs(out_dir, exist_ok=True)
out = os.path.join(out_dir, f"vs-{os.path.basename(os.path.normpath(BEFORE))}.md")
with open(out, "w", encoding="utf-8") as f:
    f.write("".join(lines))
print(out)

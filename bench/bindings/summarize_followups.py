"""Validate and summarize the longer paired binding trials."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
from statistics import median

from summarize_comparison import metric, rate

PROFILES = {
    "memory-update": (("java", "csharp"), ("memory",), "update_commit", 3000, 20000),
    "memory-batch": (("java", "csharp"), ("memory",), "batch100", 100, 500),
    "java-point": (("java",), ("memory", "file"), "point", 10000, 100000),
    "csharp-range": (("csharp",), ("memory", "file"), "range100", 1000, 5000),
}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directories", nargs="+", type=Path)
    args = parser.parse_args()
    for directory in args.directories:
        if directory != args.directories[0]:
            print()
        print(f"## {directory.name}\n")
        print("Cells show median ops/s [min–max], then median process p50/p95/p99 in µs. "
              "Ratios use paired trials.\n")
        print("| Binding | Mode | Workload | Original | Final | Final/original |")
        print("|---|---|---|---|---|---:|")
        for name, (languages, modes, workload, warmup, iterations) in PROFILES.items():
            groups = defaultdict(dict)
            for line in (directory / (name + ".jsonl")).read_text(encoding="utf-8").splitlines():
                row = json.loads(line)
                key = row["language"], row["mode"], row["version"]
                if row["trial"] in groups[key] or (row["workload"], row["warmup"], row["iterations"]) != (
                        workload, warmup, iterations):
                    raise ValueError(f"Invalid row in {name}")
                groups[key][row["trial"]] = row
            expected = {(l, m, v) for l in languages for m in modes for v in ("old", "final")}
            if set(groups) != expected or any(set(g) != set(range(1, 8)) for g in groups.values()):
                raise ValueError(f"Incomplete {name}")
            for language in languages:
                for mode in modes:
                    a, b = (groups[language, mode, v] for v in ("old", "final"))
                    if len({r["checksum"] for g in (a, b) for r in g.values()}) != 1:
                        raise ValueError(f"Checksum mismatch {name}")
                    ratios = [rate(b[t]) / rate(a[t]) for t in range(1, 8)]
                    print(f"| {language} | {mode} | {workload} | {metric(list(a.values()))} | "
                          f"{metric(list(b.values()))} | {median(ratios):.3f}× "
                          f"[{min(ratios):.3f}–{max(ratios):.3f}] |")


if __name__ == "__main__":
    main()

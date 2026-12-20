"""Validate and summarize paired architectural binding trials."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
from statistics import median

from run import COUNTS

VERSIONS = ("old", "compat", "new", "variant", "sqlite")


def rate(row):
    return row["iterations"] * 1e9 / row["total_ns"]


def cell(rows):
    rates = [rate(r) for r in rows]
    lat = [median(r[f"p{p}_ns"] for r in rows) / 1000 for p in (50, 95, 99)]
    return f"{median(rates):.0f} [{min(rates):.0f}–{max(rates):.0f}]; " + "/".join(f"{n:.1f}" for n in lat)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("files", nargs="+", type=Path)
    parser.add_argument("--trials", type=int, default=5)
    args = parser.parse_args()
    for path in args.files:
        if path != args.files[0]:
            print()
        groups = defaultdict(dict)
        for line in path.read_text(encoding="utf-8").splitlines():
            row = json.loads(line)
            key = tuple(row[k] for k in ("language", "mode", "workload", "version"))
            if row["trial"] in groups[key] or row["total_ns"] <= 0:
                raise ValueError(f"Invalid row {key}")
            groups[key][row["trial"]] = row
        keys = {(l, m, w, v) for l in ("java", "csharp") for m in ("memory", "file")
                for w in COUNTS for v in VERSIONS}
        trials = set(range(1, args.trials + 1))
        if set(groups) != keys or any(set(g) != trials for g in groups.values()):
            raise ValueError(f"Incomplete matrix in {path}")
        print(f"## {path.stem}\n")
        print("Cells show median ops/s [min–max], then median process p50/p95/p99 in µs.\n")
        print("| Binding | Mode | Workload | Original | Native only | Packed | Guarded write | SQLite |")
        print("|---|---|---|---|---|---|---|---|")
        ratios = []
        for lang in ("java", "csharp"):
            for mode in ("memory", "file"):
                for work in COUNTS:
                    sets = [groups[lang, mode, work, v] for v in VERSIONS]
                    if len({r["checksum"] for s in sets for r in s.values()}) != 1:
                        raise ValueError(f"Checksum mismatch {lang} {mode} {work}")
                    print(f"| {lang} | {mode} | {work} | " + " | ".join(cell(list(s.values())) for s in sets) + " |")
                    pairs = []
                    for a, b in zip(sets, sets[1:]):
                        values = [rate(b[t]) / rate(a[t]) for t in sorted(trials)]
                        pairs.append(f"{median(values):.2f}× [{min(values):.2f}–{max(values):.2f}]")
                    ratios.append((lang, mode, work, pairs[:3]))
        print("\n| Binding | Mode | Workload | Native/original | Packed/native | Guarded/packed |")
        print("|---|---|---|---|---|---|")
        for lang, mode, work, pairs in ratios:
            print(f"| {lang} | {mode} | {work} | " + " | ".join(pairs) + " |")
        print("\n| Binding | Workload | Guarded TrixDB memory ops/s | SQLite file ops/s | Paired ratio |")
        print("|---|---|---:|---:|---|")
        for lang in ("java", "csharp"):
            for work in COUNTS:
                a, b = groups[lang, "memory", work, "variant"], groups[lang, "file", work, "sqlite"]
                values = [rate(a[t]) / rate(b[t]) for t in sorted(trials)]
                print(f"| {lang} | {work} | {median(map(rate, a.values())):.0f} | "
                      f"{median(map(rate, b.values())):.0f} | {median(values):.2f}× [{min(values):.2f}–{max(values):.2f}] |")


if __name__ == "__main__":
    main()

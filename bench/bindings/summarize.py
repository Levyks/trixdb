"""Summarize complete runs by median across three process trials."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
from statistics import median

from run import COUNTS


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("files", nargs="+", type=Path)
    args = parser.parse_args()
    print("| Host | Binding | Mode | Workload | Engine | ops/s | p50 us | p95 us | p99 us |")
    print("|---|---|---|---|---|---:|---:|---:|---:|")
    for file in args.files:
        groups = defaultdict(list)
        for line in file.read_text(encoding="utf-8").splitlines():
            row = json.loads(line)
            groups[row["language"], row["mode"], row["workload"], row["engine"]].append(row)
        if len(groups) != 32:
            raise ValueError(f"Incomplete groups in {file}: {len(groups)}")
        for language in ("java", "csharp"):
            for mode in ("memory", "file"):
                for workload in COUNTS:
                    metrics = []
                    checksums = set()
                    for engine in ("trixdb", "sqlite"):
                        rows = groups[language, mode, workload, engine]
                        if sorted(r["trial"] for r in rows) != [1, 2, 3]:
                            raise ValueError("Missing or duplicate trial")
                        checksums.update(r["checksum"] for r in rows)
                        metrics.append((engine, median(r["iterations"] * 1e9 / r["total_ns"] for r in rows),
                                        *(median(r[f"p{p}_ns"] / 1000 for r in rows) for p in (50, 95, 99))))
                    if len(checksums) != 1:
                        raise ValueError("Checksum mismatch")
                    for engine, rate, p50, p95, p99 in metrics:
                        print(f"| {file.stem} | {language} | {mode} | {workload} | {engine} | "
                              f"{rate:.0f} | {p50:.1f} | {p95:.1f} | {p99:.1f} |")


if __name__ == "__main__":
    main()

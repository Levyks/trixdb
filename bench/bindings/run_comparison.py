"""Compare two TrixDB builds and SQLite through the same application harness."""
import argparse
import json
from pathlib import Path
import platform
import subprocess
import tempfile
import time

from run import COUNTS


def main():
    p = argparse.ArgumentParser()
    for name in ("config", "output", "scratch"):
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--versions", nargs="+", default=["old", "new", "sqlite"])
    p.add_argument("--workloads", nargs="+", choices=COUNTS, default=list(COUNTS))
    p.add_argument("--trials", type=int, default=3)
    p.add_argument("--languages", nargs="+", choices=("java", "csharp"), default=("java", "csharp"))
    p.add_argument("--modes", nargs="+", choices=("memory", "file"), default=("memory", "file"))
    p.add_argument("--warmup", type=int)
    p.add_argument("--iterations", type=int)
    args = p.parse_args()
    if args.trials < 1 or len(args.versions) < 2 or len(set(args.versions)) != len(args.versions):
        p.error("expected positive trials and distinct versions")
    if (args.warmup is None) != (args.iterations is None) or (args.warmup is not None and (args.warmup < 0 or args.iterations < 1)):
        p.error("provide both a nonnegative warmup and positive iteration count")
    config = json.loads(args.config.read_text(encoding="utf-8"))
    args.scratch.mkdir(parents=True, exist_ok=True)
    checksums = {}
    with args.output.open("x", encoding="utf-8") as out:
        for trial in range(args.trials):
            for language in args.languages:
                for mode in args.modes:
                    for workload in args.workloads:
                        warmup, iterations = COUNTS[workload]
                        if args.warmup is not None:
                            warmup, iterations = args.warmup, args.iterations
                        versions = args.versions
                        offset = trial % len(versions)
                        order = versions[offset:] + versions[:offset]
                        for version in order:
                            engine = "sqlite" if version == "sqlite" else "trixdb"
                            with tempfile.TemporaryDirectory(dir=args.scratch) as directory:
                                cmd = config[language][version] + ["--engine", engine, "--mode", mode,
                                    "--path", str(Path(directory).resolve() / "db"), "--workload", workload,
                                    "--warmup", str(warmup), "--iterations", str(iterations)]
                                proc = subprocess.run(cmd, text=True, capture_output=True, check=True)
                                row = json.loads(proc.stdout.strip().splitlines()[-1])
                                if (row["engine"], row["mode"], row["workload"], row["warmup"], row["iterations"]) != (
                                    engine, mode, workload, warmup, iterations):
                                    raise ValueError(row)
                                key = (language, mode, workload)
                                if key in checksums and checksums[key] != row["checksum"]:
                                    raise ValueError(f"Checksum mismatch: {row}")
                                checksums[key] = row["checksum"]
                                if row["total_ns"] <= 0:
                                    raise ValueError(row)
                                row.update(language=language, version=version, trial=trial + 1,
                                    host=platform.platform(), machine=platform.machine(), timestamp=time.time())
                                out.write(json.dumps(row, sort_keys=True) + "\n")
                                out.flush()


if __name__ == "__main__":
    main()

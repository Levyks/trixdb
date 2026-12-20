"""Run longer paired trials for shapes with uncertain short-run results."""
import argparse
import os
from pathlib import Path
import subprocess
import sys


def main():
    parser = argparse.ArgumentParser()
    for name in ("config", "scratch", "output-dir"):
        parser.add_argument("--" + name, type=Path, required=True)
    pause = parser.add_mutually_exclusive_group()
    pause.add_argument("--pause-on-cargo", action="store_true")
    pause.add_argument("--pause-file", type=Path)
    args = parser.parse_args()
    args.output_dir.mkdir(parents=True, exist_ok=True)
    runner = Path(__file__).with_name("run_comparison.py")
    profiles = [
        ("memory-update", ["--modes", "memory", "--workloads", "update_commit"], 3000, 20000),
        ("memory-batch", ["--modes", "memory", "--workloads", "batch100"], 100, 500),
        ("java-point", ["--languages", "java", "--workloads", "point"], 10000, 100000),
        ("csharp-range", ["--languages", "csharp", "--workloads", "range100"], 1000, 5000),
    ]
    gate = ["--pause-on-cargo"] if args.pause_on_cargo else []
    if args.pause_file:
        gate = ["--pause-file", str(args.pause_file)]
    for name, options, warmup, iterations in profiles:
        subprocess.run([sys.executable, "-B", str(runner), "--config", str(args.config),
                        "--output", str(args.output_dir / (name + ".jsonl")),
                        "--scratch", str(args.scratch), "--versions", "old", "final",
                        "--trials", "7", "--warmup", str(warmup), "--iterations", str(iterations),
                        "--resume", *gate, *options], check=True)


if __name__ == "__main__":
    main()

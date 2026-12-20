"""Compare two TrixDB builds and SQLite through the same application harness."""
import argparse
import json
from pathlib import Path
import platform
import os
import subprocess
import sys
import tempfile
import time

from run import COUNTS


class BuildPause(Exception):
    pass


def build_busy(args):
    if args.pause_file and args.pause_file.exists():
        return True
    if not args.pause_on_cargo:
        return False
    if os.name == "nt":
        listing = subprocess.run(["tasklist", "/FO", "CSV", "/NH"], capture_output=True,
                                 text=True, check=True).stdout.lower()
        return '"cargo.exe"' in listing or '"rustc.exe"' in listing
    for process in Path("/proc").glob("[0-9]*/comm"):
        try:
            if process.read_text().strip() in ("cargo", "rustc"):
                return True
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            pass
    return False


def wait_quiet(args):
    if not (args.pause_file or args.pause_on_cargo):
        return
    quiet_since = None
    while True:
        if build_busy(args):
            quiet_since = None
        elif quiet_since is None:
            quiet_since = time.monotonic()
        elif time.monotonic() - quiet_since >= args.quiet_seconds:
            return
        time.sleep(1)


def run_process(cmd, args):
    if not (args.pause_file or args.pause_on_cargo):
        return subprocess.run(cmd, text=True, capture_output=True, check=True).stdout
    if build_busy(args):
        raise BuildPause()
    proc = subprocess.Popen(cmd, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    while True:
        try:
            stdout, stderr = proc.communicate(timeout=3)
            break
        except subprocess.TimeoutExpired:
            if build_busy(args):
                proc.terminate()
                proc.communicate()
                raise BuildPause()
    if build_busy(args):
        raise BuildPause()
    if proc.returncode:
        raise subprocess.CalledProcessError(proc.returncode, cmd, stdout, stderr)
    return stdout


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
    p.add_argument("--resume", action="store_true", help="Resume after complete matched blocks")
    p.add_argument("--pause-on-cargo", action="store_true", help="Pause while local Cargo or rustc runs")
    p.add_argument("--pause-file", type=Path, help="Pause while this host-controlled marker exists")
    p.add_argument("--quiet-seconds", type=float, default=20)
    args = p.parse_args()
    if args.trials < 1 or len(args.versions) < 2 or len(set(args.versions)) != len(args.versions):
        p.error("expected positive trials and distinct versions")
    if (args.warmup is None) != (args.iterations is None) or (args.warmup is not None and (args.warmup < 0 or args.iterations < 1)):
        p.error("provide both a nonnegative warmup and positive iteration count")
    if args.quiet_seconds < 0:
        p.error("quiet seconds must be nonnegative")
    config = json.loads(args.config.read_text(encoding="utf-8"))
    args.scratch.mkdir(parents=True, exist_ok=True)
    checksums = {}
    blocks = []
    for trial in range(args.trials):
        for language in args.languages:
            for mode in args.modes:
                for workload in args.workloads:
                    versions = args.versions
                    offset = trial % len(versions)
                    blocks.append((trial, language, mode, workload, versions[offset:] + versions[:offset]))
    previous = []
    if args.resume and args.output.exists():
        previous = [json.loads(line) for line in args.output.read_text(encoding="utf-8").splitlines()]
        if len(previous) % len(args.versions) or len(previous) > len(blocks) * len(args.versions):
            p.error("output does not end at a complete block")
    for i, row in enumerate(previous):
        trial, language, mode, workload, order = blocks[i // len(args.versions)]
        version = order[i % len(order)]
        warmup, iterations = (args.warmup, args.iterations) if args.warmup is not None else COUNTS[workload]
        if (row["trial"], row["language"], row["mode"], row["workload"], row["version"],
            row["warmup"], row["iterations"]) != (trial + 1, language, mode, workload, version, warmup, iterations):
            p.error("output does not match the requested matrix")
        key = (language, mode, workload)
        if key in checksums and checksums[key] != row["checksum"]:
            p.error("existing output has inconsistent checksums")
        checksums[key] = row["checksum"]
    with args.output.open("a" if args.resume and args.output.exists() else "x", encoding="utf-8") as out:
        for trial, language, mode, workload, order in blocks[len(previous) // len(args.versions):]:
            warmup, iterations = (args.warmup, args.iterations) if args.warmup is not None else COUNTS[workload]
            retries = 0
            while True:
                records = []
                try:
                    for version in order:
                        engine = "sqlite" if version == "sqlite" else "trixdb"
                        with tempfile.TemporaryDirectory(dir=args.scratch) as directory:
                            cmd = config[language][version] + ["--engine", engine, "--mode", mode,
                                "--path", str(Path(directory).resolve() / "db"), "--workload", workload,
                                "--warmup", str(warmup), "--iterations", str(iterations)]
                            stdout = run_process(cmd, args)
                            row = json.loads(stdout.strip().splitlines()[-1])
                            if (row["engine"], row["mode"], row["workload"], row["warmup"], row["iterations"]) != (
                                engine, mode, workload, warmup, iterations):
                                raise ValueError(row)
                            key = (language, mode, workload)
                            if key in checksums and checksums[key] != row["checksum"]:
                                raise ValueError(f"Checksum mismatch: {row}")
                            if records and records[0]["checksum"] != row["checksum"]:
                                raise ValueError(f"Block checksum mismatch: {row}")
                            if row["total_ns"] <= 0:
                                raise ValueError(row)
                            row.update(language=language, version=version, trial=trial + 1,
                                host=platform.platform(), machine=platform.machine(), timestamp=time.time())
                            records.append(row)
                    break
                except BuildPause:
                    retries += 1
                    print(f"Pausing {language}/{mode}/{workload} trial {trial + 1}, retry {retries}",
                          file=sys.stderr, flush=True)
                    wait_quiet(args)
            checksums[language, mode, workload] = records[0]["checksum"]
            if args.pause_on_cargo or args.pause_file:
                for row in records:
                    row["block_retries"] = retries
            out.write("".join(json.dumps(row, sort_keys=True) + "\n" for row in records))
            out.flush()


if __name__ == "__main__":
    main()

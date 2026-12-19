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
    args = p.parse_args()
    config = json.loads(args.config.read_text(encoding="utf-8"))
    args.scratch.mkdir(parents=True, exist_ok=True)
    checksums = {}
    with args.output.open("x", encoding="utf-8") as out:
        for trial in range(3):
            for language in ("java", "csharp"):
                for mode in ("memory", "file"):
                    for workload, (warmup, iterations) in COUNTS.items():
                        versions = ("old", "new", "sqlite")
                        order = versions[trial:] + versions[:trial]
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

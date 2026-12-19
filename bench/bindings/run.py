"""Run installed binding benchmarks sequentially. Commands are JSON arrays in a config file."""
import argparse
import json
from pathlib import Path
import platform
import subprocess
import tempfile
import time

COUNTS = {"point": (3000, 20000), "range100": (300, 1500),
          "update_commit": (20, 150), "batch100": (10, 50)}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--scratch", type=Path, required=True)
    args = parser.parse_args()
    config = json.loads(args.config.read_text(encoding="utf-8"))
    args.scratch.mkdir(parents=True, exist_ok=True)
    checksums = {}
    with args.output.open("x", encoding="utf-8") as out:
        for trial in range(3):
            for language in ("java", "csharp"):
                for mode in ("memory", "file"):
                    for workload, (warmup, iterations) in COUNTS.items():
                        for engine in (("trixdb", "sqlite") if trial % 2 == 0 else ("sqlite", "trixdb")):
                            with tempfile.TemporaryDirectory(prefix="binding-bench-", dir=args.scratch) as directory:
                                cmd = config[language] + ["--engine", engine, "--mode", mode,
                                    "--path", str(Path(directory).resolve() / "db"), "--workload", workload,
                                    "--warmup", str(warmup), "--iterations", str(iterations)]
                                proc = subprocess.run(cmd, text=True, capture_output=True, check=True)
                                result = json.loads(proc.stdout.strip().splitlines()[-1])
                                for key, value in dict(engine=engine, mode=mode, workload=workload,
                                                       warmup=warmup, iterations=iterations).items():
                                    if result.get(key) != value:
                                        raise ValueError(f"Unexpected {key}: {result}")
                                if result["total_ns"] <= 0:
                                    raise ValueError("Invalid timing")
                                key = (language, mode, workload)
                                if key in checksums and checksums[key] != result["checksum"]:
                                    raise ValueError(f"Checksum mismatch for {key}: {result}")
                                checksums[key] = result["checksum"]
                                result.update(trial=trial + 1, language=language, host=platform.platform(),
                                              machine=platform.machine(), timestamp=time.time())
                                out.write(json.dumps(result, sort_keys=True) + "\n")
                                out.flush()


if __name__ == "__main__":
    main()

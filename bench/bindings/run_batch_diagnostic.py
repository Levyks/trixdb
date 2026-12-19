"""Compare individual updates with each provider's native batch API."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile
import time


def main():
    p = argparse.ArgumentParser()
    for name in ("config", "output", "scratch"):
        p.add_argument("--" + name, type=Path, required=True)
    args = p.parse_args()
    config = json.loads(args.config.read_text(encoding="utf-8"))
    args.scratch.mkdir(parents=True, exist_ok=True)
    with args.output.open("x", encoding="utf-8") as out:
        for trial in range(3):
            for lang in ("java", "csharp"):
                for mode in ("memory", "file"):
                    order = ("batch100", "native_batch100") if trial % 2 == 0 else ("native_batch100", "batch100")
                    for workload in order:
                        with tempfile.TemporaryDirectory(dir=args.scratch) as directory:
                            cmd = config[lang] + ["--engine", "trixdb", "--mode", mode,
                                "--path", str(Path(directory).resolve() / "db"), "--workload", workload,
                                "--warmup", "10", "--iterations", "50"]
                            proc = subprocess.run(cmd, text=True, capture_output=True, check=True)
                            row = json.loads(proc.stdout.strip().splitlines()[-1])
                            if row["checksum"] != 5000 or row["workload"] != workload:
                                raise ValueError(row)
                            row.update(language=lang, trial=trial + 1, timestamp=time.time())
                            out.write(json.dumps(row, sort_keys=True) + "\n")
                            out.flush()


if __name__ == "__main__":
    main()

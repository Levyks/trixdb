"""Follow-up to paired_trials.py for noisy point and join timings.

Usage: python followup_trials.py ENGINE_BEFORE ENGINE_AFTER
"""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

if len(sys.argv) != 3:
    raise SystemExit(__doc__)
records = []
with tempfile.TemporaryDirectory(prefix="trixdb-followup-") as tmp:
    for pattern, iters in [("pk_point", 10000), ("join_range_100", 1500)]:
        checks = {}
        for trial in range(3):
            for side in ([0, 1] if trial % 2 == 0 else [1, 0]):
                out = Path(tmp) / f"{pattern}-{trial}-{side}.json"
                subprocess.run([sys.argv[1 + side], "--backend", "memory",
                    "--mode", "prepared", "--dialect", "both", "--filter", pattern,
                    "--iters", str(iters), "--warmup", "100", "--seed", "12345",
                    "--out", str(out)], check=True, capture_output=True, text=True)
                samples = [s for s in json.loads(out.read_text())["samples"]
                           if s["pattern"] == pattern]
                if len(samples) != 2 or any(s.get("error") for s in samples):
                    raise RuntimeError(f"invalid samples: {samples}")
                for sample in samples:
                    dialect = sample["dialect"]
                    if dialect in checks and checks[dialect] != sample["checksum"]:
                        raise RuntimeError(f"checksum mismatch {pattern} {dialect}")
                    checks[dialect] = sample["checksum"]
                    records.append(dict(pattern=pattern, dialect=dialect,
                        trial=trial + 1, side=["before", "after"][side], iters=iters,
                        p50_ns=sample["latency"]["p50_ns"],
                        p99_ns=sample["latency"]["p99_ns"],
                        ops_per_sec=sample["ops_per_sec"],
                        allocs_per_op=sample["allocs_per_op"],
                        checksum=sample["checksum"]))
                print(pattern, trial + 1, side, flush=True)
Path(__file__).with_name("followup-trials.json").write_text(
    json.dumps(records, indent=2) + "\n", encoding="utf-8")

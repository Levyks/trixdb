"""Run three alternating paired trials with prebuilt, matched release binaries.

Usage: python paired_trials.py ENGINE_BEFORE ENGINE_AFTER WIRE_BEFORE WIRE_AFTER
The output is written beside this script. Run on an otherwise quiet host.
"""
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import sys
import tempfile

engine = sys.argv[1:3]
wire = sys.argv[3:5]
if len(engine) != 2 or len(wire) != 2:
    raise SystemExit(__doc__)
records = []
env = os.environ.copy()
env.pop("WIRE_PATTERNS_VERIFY", None)

def run(args, **kwargs):
    return subprocess.run(args, check=True, capture_output=True, text=True,
                          env=env, **kwargs)

with tempfile.TemporaryDirectory(prefix="trixdb-paired-") as tmp:
    for pattern, backend, iters in [
        ("scalar_correlated_projection", "memory", 200),
        ("join_range_100", "memory", 300),
        ("pk_point", "memory", 1000),
        ("insert_commit", "file", 100),
        ("update_pk_commit", "file", 100),
    ]:
        checks = {}
        for trial in range(3):
            for side in ([0, 1] if trial % 2 == 0 else [1, 0]):
                out = Path(tmp) / f"{pattern}-{trial}-{side}.json"
                run([engine[side], "--backend", backend, "--mode", "prepared",
                     "--dialect", "both", "--filter", pattern, "--iters",
                     str(iters), "--warmup", "30", "--seed", "12345",
                     "--out", str(out)])
                data = json.loads(out.read_text())
                samples = [s for s in data["samples"] if s["pattern"] == pattern]
                if len(samples) != 2 or any(s.get("error") for s in samples):
                    raise RuntimeError(f"invalid samples: {samples}")
                for sample in samples:
                    key = sample["dialect"]
                    checksum = sample["checksum"]
                    if key in checks and checks[key] != checksum:
                        raise RuntimeError(f"checksum mismatch {pattern} {key}")
                    checks[key] = checksum
                    records.append(dict(kind="engine", pattern=pattern,
                        backend=backend, dialect=key, trial=trial + 1,
                        side=["before", "after"][side], iters=iters,
                        p50_ns=sample["latency"]["p50_ns"],
                        p99_ns=sample["latency"]["p99_ns"],
                        ops_per_sec=sample["ops_per_sec"],
                        allocs_per_op=sample["allocs_per_op"],
                        checksum=checksum))
                print("engine", pattern, trial + 1, side, flush=True)
    for pattern, iters, warmup in [
        ("pk_point", 2000, 200), ("pk_point_text", 1000, 100),
        ("range_100", 300, 30), ("range_1000", 60, 10),
        ("insert_commit", 200, 20), ("update_commit", 200, 20),
    ]:
        for trial in range(3):
            for side in ([0, 1] if trial % 2 == 0 else [1, 0]):
                output = run([wire[side], "--protocol", "tns", "--pattern",
                              pattern, "--iters", str(iters), "--warmup",
                              str(warmup)]).stdout
                timing = re.search(r"p50 ([\d.]+) us\s+p99 ([\d.]+) us\s+([\d.]+) req/s", output)
                allocs = re.search(r"allocs/request ([\d.]+)\s+bytes/request (\d+)", output)
                if not timing or not allocs:
                    raise RuntimeError(output)
                records.append(dict(kind="wire", pattern=pattern, trial=trial + 1,
                    side=["before", "after"][side], iters=iters, warmup=warmup,
                    p50_us=float(timing[1]), p99_us=float(timing[2]),
                    requests_per_sec=float(timing[3]),
                    allocs_per_request=float(allocs[1]), bytes_per_request=int(allocs[2])))
                print("wire", pattern, trial + 1, side, flush=True)

Path(__file__).with_name("paired-trials.json").write_text(
    json.dumps(records, indent=2) + "\n", encoding="utf-8")

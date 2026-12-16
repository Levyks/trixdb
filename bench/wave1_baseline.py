"""Reproducible Wave 1 pre-refactor baseline runner and evidence verifier.

Owner E. This script is intentionally dependency-free (standard library only)
so the baseline can be reproduced from a clean checkout before any production
refactor is merged. It does not build binaries; build them first with Cargo
under the shared host queue, then run:

    python -B bench/wave1_baseline.py run \
        --default-bin <layer_baseline release binary> \
        --instrument-bin <layer_baseline --features instrument binary> \
        --compare-bin <g07_compare release binary> \
        --out-dir review/evidence/wave1/performance/<new-dir> \
        --timing-marker C:/Users/Levyks/AppData/Local/Temp/opencode/timing-window.flag

To verify an existing evidence directory:

    python -B bench/wave1_baseline.py verify \
        --manifest review/evidence/wave1/performance/<dir>/baseline-manifest.json

Every timed child process runs only while the timing marker names owner E and
carries a start/end window. Existing artifacts are never overwritten.
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import pathlib
import statistics
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
DEFAULT_SEED = "5452495844422026"
OWNER = "E"


def utc_now() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat()


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def git(args: list[str], cwd: pathlib.Path = ROOT) -> str:
    out = subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True)
    return out.stdout.strip()


def repo_state(dir_: pathlib.Path, pathspec: list[str] | None = None) -> dict:
    def run(args: list[str], cwd: pathlib.Path) -> bytes:
        p = subprocess.run(["git", *args], cwd=cwd, capture_output=True)
        return p.stdout if p.returncode == 0 else b""

    try:
        revision = run(["rev-parse", "HEAD"], dir_).decode().strip()
    except OSError:
        revision = ""
    status_args = ["status", "--porcelain", "--untracked-files=all", "--", *pathspec] if pathspec else ["status", "--porcelain", "--untracked-files=all"]
    dirty = bool(run(status_args, dir_).strip())
    diff_args = ["diff", "HEAD", "--binary", "--", *pathspec] if pathspec else ["diff", "HEAD", "--binary"]
    diff = run(diff_args, dir_)
    if pathspec:
        untracked = run(["ls-files", "--others", "--exclude-standard", "--", *pathspec], dir_).decode().splitlines()
    else:
        untracked = run(["ls-files", "--others", "--exclude-standard"], dir_).decode().splitlines()
    blob = bytearray(diff)
    for name in untracked:
        blob.extend(name.encode())
        blob.append(0)
        try:
            blob.extend((dir_ / name).read_bytes())
        except OSError:
            pass
    return {
        "revision": revision,
        "dirty": dirty,
        "diff_sha256": hashlib.sha256(bytes(blob)).hexdigest() if blob else "",
    }


def begin_marker(marker: pathlib.Path, command: list[str]) -> str:
    marker.parent.mkdir(parents=True, exist_ok=True)
    if marker.exists():
        text = marker.read_text(encoding="utf-8", errors="replace")
        if "owner=E" not in text and "owner E" not in text:
            sys.exit(f"refusing timing window: marker {marker} exists for another owner:\n{text}")
        if "end=" not in text:
            sys.exit(f"refusing timing window: marker {marker} has an open previous window:\n{text}")
    start = utc_now()
    marker.write_text(
        f"owner={OWNER}\nstart={start}\ncommand={' '.join(command)}\n",
        encoding="utf-8",
    )
    return start


def end_marker(marker: pathlib.Path, start: str) -> str:
    end = utc_now()
    with marker.open("a", encoding="utf-8") as f:
        f.write(f"end={end}\n")
    return end


def run_timed(name: str, command: list[str], out_dir: pathlib.Path, marker: pathlib.Path) -> dict:
    raw = out_dir / "raw"
    raw.mkdir(parents=True, exist_ok=True)
    stdout_path = raw / f"{name}.stdout.txt"
    stderr_path = raw / f"{name}.stderr.txt"
    for p in (stdout_path, stderr_path):
        if p.exists():
            sys.exit(f"refusing to overwrite {p}")
    start = begin_marker(marker, command)
    env = os.environ.copy()
    env["TRIXDB_TIMING_WINDOW"] = f"owner={OWNER}; start={start}; marker={marker}"
    try:
        proc = subprocess.run(command, cwd=ROOT, env=env, capture_output=True, text=True)
    finally:
        end = end_marker(marker, start)
    stdout_path.write_text(proc.stdout, encoding="utf-8")
    stderr_path.write_text(proc.stderr, encoding="utf-8")
    return {
        "name": name,
        "command": command,
        "cwd": str(ROOT),
        "timing_marker": str(marker),
        "timing_start_utc": start,
        "timing_end_utc": end,
        "exit_code": proc.returncode,
        "stdout": str(stdout_path.relative_to(ROOT)).replace("\\", "/"),
        "stderr": str(stderr_path.relative_to(ROOT)).replace("\\", "/"),
    }


def load_report(path: pathlib.Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def sample_key(s: dict) -> str:
    params = ",".join(f"{k}={v}" for k, v in sorted(s.get("params", {}).items()))
    return f"{s['layer']}/{s['workload']}/{s['variant']}/{params}"


def compare_reports(a_path: pathlib.Path, b_path: pathlib.Path) -> dict:
    a = load_report(a_path)
    b = load_report(b_path)
    out: dict = {
        "baseline": str(a_path.relative_to(ROOT)).replace("\\", "/"),
        "replica": str(b_path.relative_to(ROOT)).replace("\\", "/"),
        "same_comparable": a["manifest"]["comparable"] == b["manifest"]["comparable"],
        "same_source_revision": a["manifest"]["source"]["revision"] == b["manifest"]["source"]["revision"],
        "same_harness_revision": a["manifest"].get("harness", {}).get("revision") == b["manifest"].get("harness", {}).get("revision"),
        "deviations": [],
        "samples": [],
    }
    if not out["same_comparable"]:
        out["deviations"].append("manifest.comparable differs")
    a_map = {sample_key(s): s for s in a["samples"]}
    b_map = {sample_key(s): s for s in b["samples"]}
    if set(a_map) != set(b_map):
        out["deviations"].append("workload set differs")
    max_elapsed_ratio_dev = 0.0
    max_p50_ratio_dev = 0.0
    max_p99_ratio_dev = 0.0
    for key in sorted(set(a_map) & set(b_map)):
        sa, sb = a_map[key], b_map[key]
        checksum_ok = sa["checksum"] == sb["checksum"] and sa["checksum"]["ok"] and sb["checksum"]["ok"]
        if not checksum_ok:
            out["deviations"].append(f"{key}: checksum differs or failed")
        if sa["ops"] != sb["ops"] or sa["rows"] != sb["rows"]:
            out["deviations"].append(f"{key}: ops/rows differ")
        elapsed_ratio = sb["elapsed_ns"] / sa["elapsed_ns"] if sa["elapsed_ns"] else None
        p50_ratio = sb["latency"]["p50_ns"] / sa["latency"]["p50_ns"] if sa["latency"]["p50_ns"] else None
        p99_ratio = sb["latency"]["p99_ns"] / sa["latency"]["p99_ns"] if sa["latency"]["p99_ns"] else None
        if elapsed_ratio is not None:
            max_elapsed_ratio_dev = max(max_elapsed_ratio_dev, abs(elapsed_ratio - 1.0))
        if p50_ratio is not None:
            max_p50_ratio_dev = max(max_p50_ratio_dev, abs(p50_ratio - 1.0))
        if p99_ratio is not None:
            max_p99_ratio_dev = max(max_p99_ratio_dev, abs(p99_ratio - 1.0))
        out["samples"].append({
            "key": key,
            "checksum_ok": checksum_ok,
            "ops_baseline": sa["ops"],
            "rows_baseline": sa["rows"],
            "elapsed_ns_baseline": sa["elapsed_ns"],
            "elapsed_ns_replica": sb["elapsed_ns"],
            "elapsed_ratio": elapsed_ratio,
            "p50_ns_baseline": sa["latency"]["p50_ns"],
            "p50_ns_replica": sb["latency"]["p50_ns"],
            "p50_ratio": p50_ratio,
            "p99_ns_baseline": sa["latency"]["p99_ns"],
            "p99_ns_replica": sb["latency"]["p99_ns"],
            "p99_ratio": p99_ratio,
            "allocs_baseline": sa.get("allocs"),
            "allocs_replica": sb.get("allocs"),
            "bytes_baseline": sa.get("bytes"),
            "bytes_replica": sb.get("bytes"),
            "high_water_baseline": sa.get("high_water"),
            "high_water_replica": sb.get("high_water"),
        })
    out["summary"] = {
        "sample_count": len(out["samples"]),
        "max_abs_elapsed_ratio_deviation": max_elapsed_ratio_dev,
        "max_abs_p50_ratio_deviation": max_p50_ratio_dev,
        "max_abs_p99_ratio_deviation": max_p99_ratio_dev,
        "non_timing_deviations": out["deviations"],
    }
    return out


def ratio_or_none(num: float, den: float) -> float | None:
    return num / den if den else None


def compare_instrumentation(default_paths: list[pathlib.Path], instrument_paths: list[pathlib.Path]) -> dict:
    defaults = [load_report(p) for p in default_paths]
    instruments = [load_report(p) for p in instrument_paths]
    pairs = len(default_paths)
    default_maps = [{sample_key(s): s for s in r["samples"]} for r in defaults]
    instrument_maps = [{sample_key(s): s for s in r["samples"]} for r in instruments]
    keys = sorted(set.intersection(*(set(m) for m in default_maps + instrument_maps)))
    rows = []
    for key in keys:
        elapsed_ratios = []
        p50_ratios = []
        p99_ratios = []
        throughput_ratios = []
        checksums_equal = True
        last_default = default_maps[-1][key]
        last_instrument = instrument_maps[-1][key]
        for a_map, b_map in zip(default_maps, instrument_maps):
            sa, sb = a_map[key], b_map[key]
            if sa["checksum"] != sb["checksum"]:
                checksums_equal = False
            r = ratio_or_none(sb["elapsed_ns"], sa["elapsed_ns"])
            if r is not None:
                elapsed_ratios.append(r)
            r = ratio_or_none(sb["latency"]["p50_ns"], sa["latency"]["p50_ns"])
            if r is not None:
                p50_ratios.append(r)
            r = ratio_or_none(sb["latency"]["p99_ns"], sa["latency"]["p99_ns"])
            if r is not None:
                p99_ratios.append(r)
            r = ratio_or_none(sb["achieved_ops_per_s"], sa["achieved_ops_per_s"])
            if r is not None:
                throughput_ratios.append(r)
        rows.append({
            "key": key,
            "elapsed_ratios": elapsed_ratios,
            "elapsed_ratio": statistics.median(elapsed_ratios) if elapsed_ratios else None,
            "p50_ratios": p50_ratios,
            "p50_ratio": statistics.median(p50_ratios) if p50_ratios else None,
            "p99_ratios": p99_ratios,
            "p99_ratio": statistics.median(p99_ratios) if p99_ratios else None,
            "throughput_ratio": statistics.median(throughput_ratios) if throughput_ratios else None,
            "checksums_equal": checksums_equal,
            "ops_baseline": last_default["ops"],
            "ops_instrumented": last_instrument["ops"],
            "allocs_baseline": last_default.get("allocs"),
            "allocs_instrumented": last_instrument.get("allocs"),
            "bytes_baseline": last_default.get("bytes"),
            "bytes_instrumented": last_instrument.get("bytes"),
            "high_water_baseline": last_default.get("high_water"),
            "high_water_instrumented": last_instrument.get("high_water"),
            "retained_baseline": last_default.get("retained"),
            "retained_instrumented": last_instrument.get("retained"),
            "counters_default_plan": last_default.get("counters", {}).get("plan") is not None,
            "counters_instrumented_plan": last_instrument.get("counters", {}).get("plan") is not None,
            "counters_instrumented_stages": last_instrument.get("counters", {}).get("stages") is not None,
            "counters_instrumented_events": last_instrument.get("counters", {}).get("events") is not None,
            "decoded_columns": last_instrument.get("counters", {}).get("decoded_columns"),
            "decoded_rows": last_instrument.get("counters", {}).get("decoded_rows"),
            "rejected_rows": last_instrument.get("counters", {}).get("rejected_rows"),
            "flushes": last_instrument.get("counters", {}).get("flushes"),
            "waits": last_instrument.get("counters", {}).get("waits"),
        })
    elapsed = [r["elapsed_ratio"] for r in rows if r["elapsed_ratio"] is not None]
    p50 = [r["p50_ratio"] for r in rows if r["p50_ratio"] is not None]
    out = {
        "baseline_reports": [str(p.relative_to(ROOT)).replace("\\", "/") for p in default_paths],
        "instrumented_reports": [str(p.relative_to(ROOT)).replace("\\", "/") for p in instrument_paths],
        "pairs": pairs,
        "pairing": "alternating default/instrument quick invocations after a discarded warmup process",
        "baseline_features": defaults[0]["manifest"]["features"],
        "instrumented_features": instruments[0]["manifest"]["features"],
        "baseline_source_revision": defaults[0]["manifest"]["source"]["revision"],
        "instrumented_source_revision": instruments[0]["manifest"]["source"]["revision"],
        "sample_pairs": len(rows),
        "median_elapsed_ratio": statistics.median(elapsed) if elapsed else None,
        "max_elapsed_ratio": max(elapsed) if elapsed else None,
        "min_elapsed_ratio": min(elapsed) if elapsed else None,
        "median_p50_ratio": statistics.median(p50) if p50 else None,
        "max_p50_ratio": max(p50) if p50 else None,
        "rows": rows,
    }
    return out


def collect_missing(report_paths: list[pathlib.Path]) -> dict:
    missing: dict[str, str] = {}
    for path in report_paths:
        report = load_report(path)
        for sample in report.get("samples", []):
            for field, reason in sample.get("unavailable", {}).items():
                if field.startswith("counters."):
                    missing.setdefault(field, reason)
    return missing


def artifact_list(out_dir: pathlib.Path) -> list[dict]:
    files = []
    for path in sorted(p for p in out_dir.rglob("*") if p.is_file()):
        if path.name.endswith(".sha256") or path.name == "baseline-manifest.json":
            continue
        files.append({
            "path": str(path.relative_to(ROOT)).replace("\\", "/"),
            "bytes": path.stat().st_size,
            "sha256": sha256_file(path),
        })
    return files


def run(args: argparse.Namespace) -> int:
    out_dir = pathlib.Path(args.out_dir).resolve()
    if out_dir.exists() and any(out_dir.iterdir()):
        sys.exit(f"refusing to overwrite non-empty evidence directory {out_dir}")
    out_dir.mkdir(parents=True, exist_ok=True)
    marker = pathlib.Path(args.timing_marker).resolve()
    default_bin = pathlib.Path(args.default_bin).resolve()
    instrument_bin = pathlib.Path(args.instrument_bin).resolve()
    compare_bin = pathlib.Path(args.compare_bin).resolve()
    for p in (default_bin, instrument_bin, compare_bin):
        if not p.exists():
            sys.exit(f"missing binary {p}; build it first under the host cargo queue")

    raw = out_dir / "raw"
    raw.mkdir(parents=True, exist_ok=True)
    warmup = raw / "warmup-discarded.json"
    defaults = [raw / f"quick-default-{i}.json" for i in (1, 2, 3)]
    instruments = [raw / f"quick-instrumented-{i}.json" for i in (1, 2, 3)]
    memory = raw / "quick-memory.json"
    representative = raw / "grid-representative.json"
    quick = defaults[0]
    replica = defaults[1]

    commands: list[tuple[str, list[str]]] = [("warmup_discarded", [str(default_bin), "--quick", "--out", str(warmup)])]
    for i in range(3):
        commands.append((f"quick_default_{i + 1}", [str(default_bin), "--quick", "--out", str(defaults[i])]))
        commands.append((f"quick_instrumented_{i + 1}", [str(instrument_bin), "--quick", "--out", str(instruments[i])]))
    commands.extend([
        ("quick_memory", [str(default_bin), "--quick", "--backend", "memory", "--out", str(memory)]),
        (
            "grid_representative",
            [
                str(default_bin), "--ops", "40", "--warmup", "10", "--rows", "2000", "--no-matrix",
                "--point", "writes=rows10,projection=surv100,environment=cold_start",
                "--out", str(representative),
            ],
        ),
    ])
    runs = []
    for name, command in commands:
        print(f"[wave1] {name}: {' '.join(command)}", flush=True)
        rec = run_timed(name, command, out_dir, marker)
        if name == "warmup_discarded":
            rec["discarded"] = True
            rec["discard_reason"] = "process/filesystem warmup; not used for measurements"
        runs.append(rec)
        if rec["exit_code"] != 0:
            print(f"error: {name} exited {rec['exit_code']}; see {rec['stderr']}", file=sys.stderr)
            return 1

    report_paths = [warmup, *defaults, *instruments, memory, representative]
    for path in report_paths:
        if not path.exists():
            sys.exit(f"expected report missing: {path}")

    # Validate every report through the committed comparison tool.
    validation = subprocess.run(
        [str(compare_bin), "validate", *[str(p) for p in report_paths]],
        cwd=ROOT, capture_output=True, text=True,
    )
    (out_dir / "validation.txt").write_text(
        f"exit_code={validation.returncode}\nstdout:\n{validation.stdout}\nstderr:\n{validation.stderr}\n",
        encoding="utf-8",
    )
    if validation.returncode != 0:
        print(validation.stderr, file=sys.stderr)
        return validation.returncode

    reproducibility = compare_reports(defaults[0], defaults[1])
    reproducibility_pairs = [
        compare_reports(defaults[i], defaults[j]) for i, j in [(0, 1), (1, 2), (0, 2)]
    ]
    overhead = compare_instrumentation(defaults, instruments)
    (out_dir / "reproducibility.json").write_text(
        json.dumps({"primary_pair": reproducibility, "all_pairs": reproducibility_pairs}, indent=1),
        encoding="utf-8",
    )
    (out_dir / "instrumentation-overhead.json").write_text(json.dumps(overhead, indent=1), encoding="utf-8")

    primary = load_report(quick)
    memory_report = load_report(memory)
    representative_report = load_report(representative)
    instrumented_report = load_report(instruments[0])
    source_ok = (
        primary["manifest"]["source"]["dirty"] == "false"
        and primary["manifest"]["harness"]["dirty"] == "false"
        and primary["manifest"]["tnswire"]["dirty"] == "false"
    )
    if not source_ok:
        print("warning: a measured tree was dirty; manifest records the exact state", file=sys.stderr)

    contracts = {
        "measurement_contract": "PERFORMANCE.md#measurement-contract",
        "frozen_base_sha": "19fc6c9",
        "seed": DEFAULT_SEED,
        "quick_workload": {
            "rows": "2000",
            "ops_per_thread": "40",
            "warmup": "10",
            "txn_rows": "1",
            "workers": "4",
            "backend": "file (redb Immediate); separate quick-memory point uses memory",
            "pace": "closed_loop",
            "streamed": "false",
            "sink": "pending_fold after timed bracket; every result row checksummed",
        },
        "representative_workload": {
            "ops_per_thread": "40",
            "warmup": "10",
            "rows": "2000",
            "points": ["writes=rows10", "projection=surv100", "environment=cold_start"],
            "durability": "redb:Immediate (file)",
        },
        "declared_service_targets": "unavailable: product targets are not yet declared in PERFORMANCE.md; tradeoff table left open per contract",
        "declared_maximum_memory": "unavailable: no product cap declared; allocator count/bytes/high_water/retained are recorded",
        "declared_offered_rates": "closed-loop for all baseline points; paced open-loop supported by --pace",
        "declared_workload_weights": "unavailable: no weighted aggregate declared; per-workload results are kept separate",
        "declared_durability": "redb:Immediate matches SQLite WAL FULL semantics; memory backend is not_applicable and reported separately",
        "historical_b773fc0_comparison": {
            "preserved": True,
            "revision": "b773fc0",
            "build_fix_patch": "bench/patches/build-fix-principal-name.patch",
            "historical_results_preserved": [
                "bench/results-baseline.json",
                "bench/results-final.json",
                "bench/results-optimized-sqlite-reference.json",
                "bench/results-optimized-trixdb-only.json",
            ],
            "policy": "historical files were not modified or reused as current measurements",
        },
    }
    manifest = {
        "schema": 1,
        "kind": "trixdb.wave1.performance-baseline-manifest",
        "owner": OWNER,
        "measured_at_utc": utc_now(),
        "artifacts": [],
        "measured_revision": primary["manifest"]["source"]["revision"],
        "measured_harness_revision": primary["manifest"]["harness"]["revision"],
        "source": primary["manifest"]["source"],
        "harness": primary["manifest"]["harness"],
        "tnswire": primary["manifest"]["tnswire"],
        "git_state_at_manifest": {
            "head": git(["rev-parse", "HEAD"]),
            "branch": git(["status", "--branch", "--porcelain"]),
            "source": repo_state(ROOT, ["--", "crates", "Cargo.toml", "Cargo.lock"]),
            "harness": repo_state(ROOT, ["--", "bench"]),
            "tnswire": repo_state(ROOT.parent / "tnswire"),
        },
        "contract": contracts,
        "environment": {
            "rustc": primary["manifest"]["rustc"],
            "profile": primary["manifest"]["profile"],
            "opt_level": primary["manifest"]["opt_level"],
            "debug": primary["manifest"]["debug"],
            "target": primary["manifest"]["target"],
            "features": primary["manifest"]["features"],
            "instrumented_features": instrumented_report["manifest"]["features"],
            "allocator": primary["manifest"]["allocator"],
            "host": primary["manifest"]["host"],
            "build": primary["manifest"]["build"],
            "comparable": primary["manifest"]["comparable"],
            "datasets_quick": primary["manifest"]["datasets"],
            "datasets_memory": memory_report["manifest"]["datasets"],
            "datasets_representative": representative_report["manifest"]["datasets"],
            "binaries": {
                "default": {"path": str(default_bin), "sha256": sha256_file(default_bin)},
                "instrumented": {"path": str(instrument_bin), "sha256": sha256_file(instrument_bin)},
                "compare": {"path": str(compare_bin), "sha256": sha256_file(compare_bin)},
            },
        },
        "commands": runs,
        "verification": {
            "g07_compare_validate_exit": validation.returncode,
            "validation_file": str((out_dir / "validation.txt").relative_to(ROOT)).replace("\\", "/"),
            "source_harness_tnswire_clean_at_build": source_ok,
            "replica_same_comparable": reproducibility["same_comparable"],
            "replica_deviations": reproducibility["summary"]["non_timing_deviations"],
            "replica_max_abs_elapsed_ratio_deviation": reproducibility["summary"]["max_abs_elapsed_ratio_deviation"],
            "replica_max_abs_p50_ratio_deviation": reproducibility["summary"]["max_abs_p50_ratio_deviation"],
            "replica_max_abs_p99_ratio_deviation": reproducibility["summary"]["max_abs_p99_ratio_deviation"],
            "all_reports_have_checksums_ok": all(
                s["checksum"]["ok"] and s["checksum"]["expected"] == s["checksum"]["observed"]
                for p in report_paths for s in load_report(p)["samples"]
            ),
        },
        "reproducibility": {
            "file": str((out_dir / "reproducibility.json").relative_to(ROOT)).replace("\\", "/"),
            "summary": reproducibility["summary"],
        },
        "instrumentation_overhead": {
            "file": str((out_dir / "instrumentation-overhead.json").relative_to(ROOT)).replace("\\", "/"),
            "pairs": overhead["pairs"],
            "median_elapsed_ratio": overhead["median_elapsed_ratio"],
            "max_elapsed_ratio": overhead["max_elapsed_ratio"],
            "min_elapsed_ratio": overhead["min_elapsed_ratio"],
            "median_p50_ratio": overhead["median_p50_ratio"],
            "max_p50_ratio": overhead["max_p50_ratio"],
        },
        "missing_counters": collect_missing(report_paths),
        "limitations": [
            "Quick and representative measurements are real host measurements, not a full release qualification grid; heavy 1M/10k-row/1000-partition points were not run.",
            "Instrumented build enables trixdb-sql/trixdb-engine test-support and trixdb-core/stage-profile; trixdb-storage join-profile is disabled, so storage_profile remains null with a reason.",
            "Missing production hooks: visited cells, applied bytes and publication-lock acquisition wait have no counter; publication-lock-held duration is the stage-profile Publication span; see missing_counters.",
            "p99 verdicts need >=1000 requests per run; quick runs use 40 requests per thread, so the replica comparison is a pipeline/reproducibility check, not a regression claim.",
            "A discarded warmup process precedes the three alternating default/instrument pairs; an earlier attempt without it showed cold/order bias and was discarded.",
            "Power policy and background load were queried at manifest time; other workers may toggle build load outside the short timing window (recorded in host.background).",
        ],
    }
    manifest_path = out_dir / "baseline-manifest.json"
    manifest["artifacts"] = artifact_list(out_dir)
    manifest_path.write_text(json.dumps(manifest, indent=1), encoding="utf-8")
    sidecar = out_dir / "baseline-manifest.sha256"
    sidecar.write_text(f"{sha256_file(manifest_path)}  {manifest_path.relative_to(ROOT).as_posix()}\n", encoding="utf-8")
    print(f"wrote {manifest_path} ({len(manifest['artifacts'])} artifacts)")
    return 0


def verify(args: argparse.Namespace) -> int:
    manifest_path = pathlib.Path(args.manifest).resolve()
    sidecar = manifest_path.with_suffix(".sha256")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    failures = []
    if sidecar.exists():
        expected = sidecar.read_text(encoding="utf-8").split()[0]
        actual = sha256_file(manifest_path)
        if expected != actual:
            failures.append(f"manifest sha256 mismatch: {actual} != {expected}")
    else:
        failures.append(f"missing sidecar {sidecar}")
    for item in manifest.get("artifacts", []):
        path = ROOT / item["path"]
        if not path.exists():
            failures.append(f"missing artifact {item['path']}")
            continue
        actual = sha256_file(path)
        if actual != item["sha256"]:
            failures.append(f"sha256 mismatch {item['path']}: {actual} != {item['sha256']}")
        if path.stat().st_size != item["bytes"]:
            failures.append(f"size mismatch {item['path']}")
    if failures:
        for f in failures:
            print(f"FAIL: {f}", file=sys.stderr)
        return 1
    print(f"ok: {len(manifest.get('artifacts', []))} artifacts verified; manifest sha256 matches sidecar")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--default-bin", required=True)
    r.add_argument("--instrument-bin", required=True)
    r.add_argument("--compare-bin", required=True)
    r.add_argument("--out-dir", required=True)
    r.add_argument("--timing-marker", required=True)
    r.set_defaults(func=run)
    v = sub.add_parser("verify")
    v.add_argument("--manifest", required=True)
    v.set_defaults(func=verify)
    args = ap.parse_args()
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())

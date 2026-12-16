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
import shutil
import statistics
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[1]
DEFAULT_SEED_HEX = "5452495844422026"
DEFAULT_SEED = str(0x5452495844422026)
OWNER = "E"
FROZEN_BASE_REV = "19fc6c9"
EXPECTED_WIRE_PIN = "b17cff6c54f06025a0bb4ace2e47c4018aeb5d34"
ENGINE_PATHSPEC = ["crates", "Cargo.toml", "Cargo.lock"]
HARNESS_PATHSPEC = ["bench"]
MEASURED_PATHSPEC = [*ENGINE_PATHSPEC, *HARNESS_PATHSPEC]
EXPECTED_COMMANDS = [
    "warmup_discarded",
    "quick_default_1",
    "quick_instrumented_1",
    "quick_default_2",
    "quick_instrumented_2",
    "quick_default_3",
    "quick_instrumented_3",
    "quick_memory",
    "grid_representative",
]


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


def git_bytes(args: list[str], cwd: pathlib.Path = ROOT) -> bytes | None:
    try:
        p = subprocess.run(["git", *args], cwd=cwd, capture_output=True)
    except OSError:
        return None
    return p.stdout if p.returncode == 0 else None


def git_rev(cwd: pathlib.Path, rev: str) -> str | None:
    out = git_bytes(["rev-parse", "--verify", f"{rev}^{{commit}}"], cwd)
    return out.decode().strip() if out else None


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


def tree_identity(dir_: pathlib.Path, rev: str, pathspec: list[str] | None = None) -> dict:
    """Identity of checked paths at `rev`, derived from Git tree objects."""
    args = ["ls-tree", "-r", "-z", rev]
    if pathspec:
        args += ["--", *pathspec]
    raw = git_bytes(args, dir_)
    if raw is None:
        return {"resolved_revision": rev, "tree_sha256": None, "entries": 0}
    entries = [e for e in raw.split(b"\0") if e]
    return {
        "resolved_revision": git_rev(dir_, rev),
        "tree_sha256": hashlib.sha256(raw).hexdigest(),
        "entries": len(entries),
    }


def changed_paths(dir_: pathlib.Path, a: str, b: str, pathspec: list[str]) -> list[str]:
    raw = git_bytes(["diff", "--name-only", a, b, "--", *pathspec], dir_) or b""
    return sorted(p for p in raw.decode().splitlines() if p)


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


def report_arg(command: list[str]) -> str | None:
    for i, arg in enumerate(command):
        if arg == "--out" and i + 1 < len(command):
            return command[i + 1]
    return None


def rel(path: pathlib.Path) -> str:
    try:
        return str(path.resolve().relative_to(ROOT.resolve())).replace("\\", "/")
    except ValueError:
        return str(path)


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
    except OSError:
        end = end_marker(marker, start)
        raise
    finally:
        if "end" not in locals():
            end = end_marker(marker, start)
    stdout_path.write_text(proc.stdout, encoding="utf-8")
    stderr_path.write_text(proc.stderr, encoding="utf-8")
    report = report_arg(command)
    return {
        "name": name,
        "command": command,
        "report": rel(pathlib.Path(report)) if report else None,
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


def status_porcelain(dir_: pathlib.Path, pathspec: list[str]) -> str:
    args = ["status", "--porcelain", "--untracked-files=all"]
    if pathspec:
        args += ["--", *pathspec]
    raw = git_bytes(args, dir_)
    return raw.decode(errors="replace").strip() if raw else ""


def workload_signature(report: dict) -> dict:
    sig = {}
    for s in report.get("samples", []):
        params = ",".join(f"{k}={v}" for k, v in sorted(s.get("params", {}).items()))
        key = f"{s['layer']}/{s['workload']}/{s['variant']}/{params}"
        sig[key] = {
            "ops": s.get("ops"),
            "rows": s.get("rows"),
            "seed": s.get("seed"),
            "expected": s.get("checksum", {}).get("expected"),
        }
    return sig


def signature_digest(sig: dict) -> str:
    return hashlib.sha256(json.dumps(sig, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def verify_baseline(
    manifest_path: pathlib.Path,
    *,
    expected_frozen_rev: str = FROZEN_BASE_REV,
    expected_wire_pin: str = EXPECTED_WIRE_PIN,
    check_sidecar: bool = True,
    check_current_tree: bool = True,
    data_root: pathlib.Path = ROOT,
    compare_bin: str | None = None,
) -> tuple[list[str], dict]:
    failures: list[str] = []

    def fail(message: str) -> None:
        failures.append(message)

    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if manifest.get("schema") != 1 or manifest.get("kind") != "trixdb.wave1.performance-baseline-manifest":
        fail("manifest: unexpected schema/kind")
    if check_sidecar:
        sidecar = manifest_path.with_suffix(".sha256")
        if not sidecar.exists():
            fail(f"sidecar: missing {sidecar}")
        else:
            expected = sidecar.read_text(encoding="utf-8").split()[0]
            actual = sha256_file(manifest_path)
            if expected != actual:
                fail(f"sidecar: manifest sha256 mismatch: {actual} != {expected}")

    artifact_digests = {}
    for item in manifest.get("artifacts", []):
        artifact_digests[item.get("path")] = item
        path = data_root / item.get("path", "")
        if not path.exists():
            fail(f"missing-artifact: {item.get('path')}")
            continue
        actual = sha256_file(path)
        if actual != item.get("sha256"):
            fail(f"checksum: sha256 mismatch {item.get('path')}: {actual} != {item.get('sha256')}")
        if path.stat().st_size != item.get("bytes"):
            fail(f"checksum: size mismatch {item.get('path')}")

    frozen_commit = git_rev(ROOT, expected_frozen_rev)
    if not frozen_commit:
        fail(f"engine-tree: frozen base revision {expected_frozen_rev!r} is unresolvable")
        frozen_engine = {"resolved_revision": None, "tree_sha256": None, "entries": 0}
    else:
        frozen_engine = tree_identity(ROOT, frozen_commit, ENGINE_PATHSPEC)
    contract = manifest.get("contract", {})
    contract_frozen = contract.get("frozen_base_sha")
    if contract_frozen is not None:
        resolved_contract_frozen = git_rev(ROOT, str(contract_frozen))
        if resolved_contract_frozen != frozen_commit:
            fail(f"engine-tree: manifest contract frozen_base_sha {contract_frozen!r} resolves to {resolved_contract_frozen}, expected {frozen_commit}")
    reviewed_deltas = contract.get("reviewed_build_only_deltas", [])
    if not isinstance(reviewed_deltas, list):
        fail("engine-delta: contract.reviewed_build_only_deltas must be a list")
        reviewed_deltas = []

    current_engine = {"resolved_revision": git_rev(ROOT, "HEAD"), "tree_sha256": None, "entries": 0}
    current_harness = {"resolved_revision": git_rev(ROOT, "HEAD"), "tree_sha256": None, "entries": 0}
    current_status = ""
    if current_engine["resolved_revision"]:
        current_engine = tree_identity(ROOT, "HEAD", ENGINE_PATHSPEC)
        current_harness = tree_identity(ROOT, "HEAD", HARNESS_PATHSPEC)
    current_status = status_porcelain(ROOT, MEASURED_PATHSPEC)
    if check_current_tree and current_status:
        fail(f"dirty-tree: current measured paths (engine+harness) are dirty: {current_status.splitlines()[:4]}")
    if check_current_tree and frozen_engine.get("tree_sha256") and current_engine.get("tree_sha256") != frozen_engine.get("tree_sha256"):
        fail(f"engine-tree: current HEAD engine paths {current_engine.get('tree_sha256')} differ from frozen base {frozen_engine.get('tree_sha256')}")

    sibling = ROOT.parent / "tnswire"
    wire_pin_commit = git_rev(sibling, expected_wire_pin) if sibling.exists() else None
    sib_state = repo_state(sibling) if sibling.exists() else {"revision": "", "dirty": True, "diff_sha256": ""}
    sibling_tree = tree_identity(sibling, "HEAD", []) if sibling.exists() else {"resolved_revision": None, "tree_sha256": None, "entries": 0}
    if not sibling.exists():
        fail(f"wire-pin: sibling tnswire missing at {sibling}")
    elif wire_pin_commit is None:
        fail(f"wire-pin: expected clean wire pin {expected_wire_pin!r} is not a commit in sibling")
    if sib_state["dirty"] or sib_state["diff_sha256"]:
        fail(f"dirty-tree: sibling tnswire is dirty (revision={sib_state['revision']}, diff_sha256={sib_state['diff_sha256']})")
    if wire_pin_commit and sib_state["revision"] != wire_pin_commit:
        fail(f"wire-pin: sibling HEAD {sib_state['revision']} differs from clean pin {wire_pin_commit}")

    top_source = manifest.get("source", {})
    top_harness = manifest.get("harness", {})
    top_wire = manifest.get("tnswire", {})
    if top_source.get("dirty") != "false":
        fail(f"dirty-tree: manifest source dirty={top_source.get('dirty')!r}")
    if top_source.get("dirty_diff_sha256"):
        fail("dirty-tree: manifest source dirty diff hash is non-empty")
    if top_harness.get("dirty") != "false":
        fail(f"dirty-tree: manifest harness dirty={top_harness.get('dirty')!r}")
    if top_harness.get("diff_sha256"):
        fail("dirty-tree: manifest harness dirty diff hash is non-empty")
    if top_wire.get("present") is not True:
        fail("wire-pin: manifest says tnswire is absent")
    if top_wire.get("dirty") != "false":
        fail(f"dirty-tree: manifest tnswire dirty={top_wire.get('dirty')!r}")
    if top_wire.get("patch_sha256"):
        fail("wire-pin: manifest has non-empty tnswire patch hash")
    if wire_pin_commit and top_wire.get("revision") != wire_pin_commit:
        fail(f"wire-pin: manifest tnswire revision {top_wire.get('revision')!r} differs from clean pin {wire_pin_commit}")

    commands = {c.get("name"): c for c in manifest.get("commands", []) if isinstance(c, dict)}
    for name in EXPECTED_COMMANDS:
        if name not in commands:
            fail(f"missing-report: command record {name} is absent")
    reports_by_name: dict[str, dict] = {}
    report_info: dict[str, dict] = {}
    report_paths: list[pathlib.Path] = []
    for name in EXPECTED_COMMANDS:
        rec = commands.get(name)
        if not rec:
            continue
        if rec.get("exit_code") != 0:
            fail(f"failed-report: command {name} exit_code={rec.get('exit_code')}")
        report_rel = rec.get("report")
        if not report_rel:
            from_args = report_arg(rec.get("command", []))
            report_rel = rel(pathlib.Path(from_args)) if from_args else None
        if not report_rel:
            fail(f"missing-report: command {name} has no report path")
            continue
        path = data_root / report_rel
        report_paths.append(path)
        if report_rel not in artifact_digests:
            fail(f"missing-artifact: report {name} ({report_rel}) is not listed in manifest artifacts")
        if not path.exists():
            fail(f"missing-report: command {name} report {report_rel} does not exist")
            continue
        try:
            report = json.loads(path.read_text(encoding="utf-8"))
        except Exception as exc:
            fail(f"failed-report: command {name} report {report_rel} is not valid JSON: {exc}")
            continue
        reports_by_name[name] = report
        if report.get("schema_version") != 1 or report.get("kind") != "trixdb.g07.layer-report":
            fail(f"failed-report: {name} report schema/kind mismatch")
        integrity = report.get("integrity") or {}
        if integrity.get("algorithm") != "sha256" or not integrity.get("digest"):
            fail(f"failed-report: {name} report has no valid integrity envelope")
        rm = report.get("manifest", {})
        src = rm.get("source", {})
        harn = rm.get("harness", {})
        wire = rm.get("tnswire", {})
        if src.get("dirty") != "false":
            fail(f"dirty-tree: {name} report source dirty={src.get('dirty')!r}")
        if src.get("dirty_diff_sha256"):
            fail(f"dirty-tree: {name} report has non-empty source dirty diff hash")
        if src.get("overlay") is not None:
            fail(f"dirty-tree: {name} report was built from an overlay")
        if harn.get("dirty") != "false":
            fail(f"dirty-tree: {name} report harness dirty={harn.get('dirty')!r}")
        if harn.get("diff_sha256"):
            fail(f"dirty-tree: {name} report has non-empty harness dirty diff hash")
        if wire.get("present") is not True:
            fail(f"wire-pin: {name} report says tnswire is absent")
        if wire.get("dirty") != "false":
            fail(f"dirty-tree: {name} report tnswire dirty={wire.get('dirty')!r}")
        if wire.get("patch_sha256"):
            fail(f"wire-pin: {name} report has non-empty tnswire patch hash")
        if wire_pin_commit and wire.get("revision") != wire_pin_commit:
            fail(f"wire-pin: {name} report tnswire revision {wire.get('revision')!r} differs from clean pin {wire_pin_commit}")

        source_rev = str(src.get("revision", ""))
        harness_rev = str(harn.get("revision", ""))
        if manifest.get("measured_revision") not in (None, source_rev):
            fail(f"revision-mismatch: {name} source revision {source_rev!r} differs from manifest measured_revision {manifest.get('measured_revision')!r}")
        if manifest.get("measured_harness_revision") not in (None, harness_rev):
            fail(f"revision-mismatch: {name} harness revision {harness_rev!r} differs from manifest measured_harness_revision {manifest.get('measured_harness_revision')!r}")
        engine_id = tree_identity(ROOT, source_rev, ENGINE_PATHSPEC) if git_rev(ROOT, source_rev) else {"resolved_revision": None, "tree_sha256": None, "entries": 0}
        harness_id = tree_identity(ROOT, harness_rev, HARNESS_PATHSPEC) if git_rev(ROOT, harness_rev) else {"resolved_revision": None, "tree_sha256": None, "entries": 0}
        if engine_id.get("tree_sha256") is None:
            fail(f"engine-tree: {name} source revision {source_rev!r} is unresolvable")
        if harness_id.get("tree_sha256") is None:
            fail(f"harness-revision: {name} harness revision {harness_rev!r} is unresolvable")
        if frozen_commit and git_rev(ROOT, source_rev):
            changed = changed_paths(ROOT, frozen_commit, source_rev, ENGINE_PATHSPEC)
            unexpected = [p for p in changed if p not in reviewed_deltas]
            if unexpected:
                fail(f"engine-delta: {name} engine paths differ from frozen base {frozen_commit}: {unexpected[:8]}")
            if engine_id.get("tree_sha256") != frozen_engine.get("tree_sha256"):
                fail(f"engine-tree: {name} engine tree {engine_id.get('tree_sha256')} differs from frozen base {frozen_engine.get('tree_sha256')}")
        if current_harness.get("tree_sha256") and harness_id.get("tree_sha256") != current_harness.get("tree_sha256"):
            fail(f"harness-revision: {name} harness bench tree {harness_id.get('tree_sha256')} differs from current clean bench tree {current_harness.get('tree_sha256')}")

        samples = report.get("samples", [])
        if not samples:
            fail(f"failed-report: {name} report has no samples")
        for s in samples:
            cks = s.get("checksum") or {}
            if not cks.get("ok") or cks.get("expected") != cks.get("observed"):
                fail(f"failed-report: {name} sample {sample_key(s)} checksum failed")
            if s.get("errors", 0) != 0:
                fail(f"failed-report: {name} sample {sample_key(s)} errors={s.get('errors')}")
        report_info[name] = {
            "report": report_rel,
            "sha256": artifact_digests.get(report_rel, {}).get("sha256"),
            "bytes": artifact_digests.get(report_rel, {}).get("bytes"),
            "source_revision": src.get("revision"),
            "source_dirty": src.get("dirty"),
            "harness_revision": harn.get("revision"),
            "harness_dirty": harn.get("dirty"),
            "tnswire_revision": wire.get("revision"),
            "tnswire_dirty": wire.get("dirty"),
            "engine_tree_sha256": engine_id.get("tree_sha256"),
            "harness_tree_sha256": harness_id.get("tree_sha256"),
            "features": rm.get("features"),
            "samples": len(samples),
            "workload_signature_sha256": signature_digest(workload_signature(report)),
        }

    # Workload identity and contract checks.
    quick_names = [n for n in EXPECTED_COMMANDS if n.startswith("quick_") or n == "warmup_discarded"]
    quick_sigs = {}
    quick_contract = contract.get("quick_workload", {})
    seed_expected = contract.get("seed")
    if seed_expected is not None:
        try:
            seed_text = str(int(str(seed_expected), 10))
        except ValueError:
            seed_text = None
            fail(f"workload-mismatch: contract seed {seed_expected!r} is not decimal")
    else:
        seed_text = None
    for name in quick_names:
        report = reports_by_name.get(name)
        if not report:
            continue
        if name != "quick_memory":
            quick_sigs[name] = workload_signature(report)
        if len(report.get("samples", [])) != 42:
            fail(f"workload-mismatch: {name} quick report has {len(report.get('samples', []))} samples, expected 42")
        comp = report.get("manifest", {}).get("comparable", {})
        expected_comp = {
            "rows": str(quick_contract.get("rows", "2000")),
            "ops": str(quick_contract.get("ops_per_thread", "40")),
            "warmup": str(quick_contract.get("warmup", "10")),
            "txn_rows": str(quick_contract.get("txn_rows", "1")),
            "workers": str(quick_contract.get("workers", "4")),
            "streamed": str(quick_contract.get("streamed", "false")),
            "pace": str(quick_contract.get("pace", "closed_loop")),
            "backend": "memory" if name == "quick_memory" else "file",
            "quick": "true",
        }
        for key, expected in expected_comp.items():
            if comp.get(key) != expected:
                fail(f"workload-mismatch: {name} comparable.{key}={comp.get(key)!r}, expected {expected!r}")
        if seed_text is not None and str(report.get("manifest", {}).get("seed")) != seed_text:
            fail(f"workload-mismatch: {name} report seed {report.get('manifest', {}).get('seed')} != contract seed {seed_text}")
        if str(comp.get("seed")) != seed_text and seed_text is not None:
            fail(f"workload-mismatch: {name} comparable.seed {comp.get('seed')} != contract seed {seed_text}")
        for s in report.get("samples", []):
            if seed_text is not None and str(s.get("seed")) != seed_text:
                fail(f"workload-mismatch: {name} sample seed {s.get('seed')} != {seed_text}")
        if "quick=true" not in str(comp.get("grid_selection", "")):
            fail(f"workload-mismatch: {name} grid selection {comp.get('grid_selection')!r} is not quick")
    if quick_sigs:
        anchor_name, anchor_sig = next(iter(quick_sigs.items()))
        anchor_sha = signature_digest(anchor_sig)
        for name, sig in quick_sigs.items():
            if signature_digest(sig) != anchor_sha:
                fail(f"workload-mismatch: {name} workload signature differs from {anchor_name}")
    else:
        anchor_sha = None

    rep = reports_by_name.get("grid_representative")
    rep_sig_sha = None
    if rep:
        comp = rep.get("manifest", {}).get("comparable", {})
        rep_contract = contract.get("representative_workload", {})
        expected_comp = {
            "rows": str(rep_contract.get("rows", "2000")),
            "ops": str(rep_contract.get("ops_per_thread", "40")),
            "warmup": str(rep_contract.get("warmup", "10")),
            "txn_rows": "1",
            "workers": "4",
            "streamed": "false",
            "pace": "closed_loop",
            "backend": "file",
            "quick": "false",
        }
        for key, expected in expected_comp.items():
            if comp.get(key) != expected:
                fail(f"workload-mismatch: grid_representative comparable.{key}={comp.get(key)!r}, expected {expected!r}")
        if seed_text is not None and str(rep.get("manifest", {}).get("seed")) != seed_text:
            fail(f"workload-mismatch: grid_representative report seed differs from contract seed {seed_text}")
        rep_sig = workload_signature(rep)
        rep_sig_sha = signature_digest(rep_sig)
        samples = rep.get("samples", [])
        if len(samples) != 13:
            fail(f"workload-mismatch: grid_representative has {len(samples)} samples, expected 13")
        scans = [s for s in samples if s.get("workload") == "scan_w12_p3_s100" and s.get("params", {}).get("axis_projection") == "surv100" and s.get("variant") == "close"]
        writes = [s for s in samples if s.get("workload") == "write_chain" and s.get("params", {}).get("axis_writes") == "rows10"]
        colds = [s for s in samples if s.get("workload") == "pk_read" and s.get("params", {}).get("axis_environment") == "cold_start" and s.get("layer") == "Session"]
        if {s.get("layer") for s in scans} != {"RowStore", "Physical", "Session", "Wire"} or len(scans) != 4:
            fail("workload-mismatch: grid_representative surv100 scan layer set differs")
        write_keys = {(s.get("layer"), s.get("variant")) for s in writes}
        expected_write_keys = {
            ("Redb", "close"), ("OrderedKv", "close"), ("Transaction", "close"), ("RowStore", "close"),
            ("Session", "close"), ("Session", "end_to_end"), ("Wire", "close"), ("Wire", "end_to_end"),
        }
        if write_keys != expected_write_keys or len(writes) != 8:
            fail(f"workload-mismatch: grid_representative writes=rows10 sample set differs: {sorted(write_keys)}")
        if len(colds) != 1:
            fail("workload-mismatch: grid_representative cold_start pk_read sample missing or duplicated")

    validation_file = manifest.get("verification", {}).get("validation_file")
    if validation_file:
        vf = data_root / validation_file
        if not vf.exists():
            fail(f"missing-report: validation file {validation_file} missing")
        elif not vf.read_text(encoding="utf-8").startswith("exit_code=0"):
            fail(f"failed-report: validation file {validation_file} does not report exit_code=0")
    if manifest.get("verification", {}).get("g07_compare_validate_exit") != 0:
        fail("failed-report: g07_compare validate exit is not 0")
    if manifest.get("verification", {}).get("all_reports_have_checksums_ok") is not True:
        fail("failed-report: all_reports_have_checksums_ok is not true")
    if compare_bin is not None and report_paths:
        p = subprocess.run([str(compare_bin), "validate", *[str(x) for x in report_paths]], cwd=ROOT, capture_output=True, text=True)
        if p.returncode != 0:
            fail(f"failed-report: supplied g07_compare validate exited {p.returncode}: {p.stderr.strip()[:300]}")

    env_binaries = manifest.get("environment", {}).get("binaries", {})
    binary_provenance = {}
    for role, spec in env_binaries.items():
        bin_path = pathlib.Path(spec.get("path", ""))
        exists = bin_path.exists()
        actual_sha = sha256_file(bin_path) if exists else None
        if exists and actual_sha != spec.get("sha256"):
            fail(f"checksum: binary {role} sha256 {actual_sha} != manifest {spec.get('sha256')}")
        role_reports = []
        for name, rec in commands.items():
            cmd = rec.get("command") or []
            if not cmd:
                continue
            if pathlib.Path(cmd[0]).resolve() == bin_path.resolve():
                role_reports.append(name)
        identity_values = {}
        for key in ("source_revision", "harness_revision", "tnswire_revision", "engine_tree_sha256", "harness_tree_sha256", "features"):
            vals = sorted({str(report_info.get(n, {}).get(key)) for n in role_reports if n in report_info})
            identity_values[key] = vals[0] if len(vals) == 1 else vals
        binary_provenance[role] = {
            "recorded_path": spec.get("path"),
            "recorded_sha256": spec.get("sha256"),
            "available_at_verification": exists,
            "actual_sha256": actual_sha,
            "sha256_matches_record": (actual_sha == spec.get("sha256")) if exists else None,
            "commands": sorted(role_reports),
            "identities_from_embedded_report_manifests": identity_values,
        }

    provenance = {
        "schema": 1,
        "kind": "trixdb.wave1.performance-provenance",
        "generated_at_utc": utc_now(),
        "promotion_decision": "accepted" if not failures else "rejected",
        "failures": failures,
        "frozen_base": {
            "requested_revision": expected_frozen_rev,
            "resolved_revision": frozen_commit,
            "engine_paths": ENGINE_PATHSPEC,
            "engine_tree_sha256": frozen_engine.get("tree_sha256"),
            "entries": frozen_engine.get("entries"),
            "reviewed_build_only_deltas": reviewed_deltas,
        },
        "measured_sources": {
            n: report_info[n]
            for n in sorted(report_info)
        },
        "current_tree": {
            "head": current_engine.get("resolved_revision"),
            "measured_paths_status_porcelain": current_status,
            "clean_measured_paths": current_status == "",
            "engine_tree_sha256": current_engine.get("tree_sha256"),
            "harness_tree_sha256": current_harness.get("tree_sha256"),
            "engine_tree_equals_frozen_base": current_engine.get("tree_sha256") == frozen_engine.get("tree_sha256"),
        },
        "wire_pin": {
            "expected_pin": expected_wire_pin,
            "resolved_expected_commit": wire_pin_commit,
            "sibling_head": sib_state.get("revision"),
            "sibling_dirty": sib_state.get("dirty"),
            "sibling_diff_sha256": sib_state.get("diff_sha256"),
            "sibling_tree_sha256": sibling_tree.get("tree_sha256"),
            "sibling_tree_entries": sibling_tree.get("entries"),
            "matches_expected_clean_pin": bool(wire_pin_commit and sib_state.get("revision") == wire_pin_commit and not sib_state.get("dirty") and not sib_state.get("diff_sha256")),
        },
        "binaries": binary_provenance,
        "workload_identity": {
            "quick_reports": sorted(quick_sigs),
            "quick_workload_signature_sha256": anchor_sha,
            "quick_sample_count": 42,
            "representative_report": "grid_representative",
            "representative_workload_signature_sha256": rep_sig_sha,
            "representative_sample_count": 13,
            "all_quick_signatures_match": len({signature_digest(s) for s in quick_sigs.values()}) <= 1,
        },
        "lock_timing_distinction": {
            "publication_lock_held": {
                "field": "counters.publication_lock_duration_ns",
                "source": "trixdb_core::stage::Stage::Publication span entered inside the publication.write() guard in trixdb-storage commit coordinator",
                "semantics": "duration holding the publication lock (includes physical apply, completion hooks and sequence publication); not lock acquisition wait",
                "available_in": "instrumented reports when stage-profile is enabled; null with reason otherwise",
            },
            "publication_lock_wait": {
                "field": None,
                "semantics": "time blocked acquiring publication.write() before the lock-held span",
                "status": "unavailable",
                "reason": "not instrumented; CommitMetrics exposes publication_nanos but no publication-lock acquisition wait counter",
                "hook_request": "record publication.write() acquisition wait separately in crates/trixdb-storage/src/txn.rs commit coordinator",
            },
        },
        "artifact_digests": {
            "baseline_manifest": rel(manifest_path),
            "artifacts_count": len(manifest.get("artifacts", [])),
            "reports": {n: {"report": v["report"], "sha256": v["sha256"], "bytes": v["bytes"]} for n, v in report_info.items()},
        },
        "reproduction": {
            "manifest_verify": f"python -B bench/wave1_baseline.py verify --manifest {rel(manifest_path)}",
            "report_validate": "python -B review/roadmap/check.py bench 900 build --locked --release --bin g07_compare; then g07_compare validate <raw reports>",
            "rerun": "build layer_baseline default and --features instrument at the measured commits, then run bench/wave1_baseline.py run with --default-bin/--instrument-bin/--compare-bin/--out-dir/--timing-marker",
        },
    }
    return failures, provenance


def make_rejection_tests(manifest_path: pathlib.Path, *, expected_frozen_rev: str, expected_wire_pin: str) -> dict:
    source_dir = manifest_path.parent
    temp = pathlib.Path(tempfile.mkdtemp(prefix="wave1-provenance-tests-"))
    results = []
    try:
        def copy_case(case: str) -> tuple[pathlib.Path, pathlib.Path]:
            dst_root = temp / case
            rel_dir = source_dir.resolve().relative_to(ROOT.resolve())
            dst_dir = dst_root / rel_dir
            shutil.copytree(source_dir, dst_dir)
            return dst_root, dst_dir / manifest_path.name

        def mutate_manifest(case: str, mutator, expected: str, *, verify_kwargs: dict | None = None) -> None:
            root, mpath = copy_case(case)
            manifest = json.loads(mpath.read_text(encoding="utf-8"))
            mutator(root, mpath, manifest)
            mpath.write_text(json.dumps(manifest, indent=1), encoding="utf-8")
            kwargs = dict(
                expected_frozen_rev=expected_frozen_rev,
                expected_wire_pin=expected_wire_pin,
                check_sidecar=False,
                check_current_tree=True,
                data_root=root,
                compare_bin=None,
            )
            if verify_kwargs:
                kwargs.update(verify_kwargs)
            failures, _ = verify_baseline(mpath, **kwargs)
            matched = [f for f in failures if expected in f]
            results.append({
                "case": case,
                "expected_rejection": expected,
                "rejected": bool(failures),
                "matched_expected_reason": bool(matched),
                "passed": bool(failures) and bool(matched),
                "failure_sample": failures[:5],
            })

        def update_report_artifact(manifest: dict, report_rel: str, path: pathlib.Path) -> None:
            for item in manifest.get("artifacts", []):
                if item.get("path") == report_rel:
                    item["sha256"] = sha256_file(path)
                    item["bytes"] = path.stat().st_size

        def report_rel_of(manifest: dict, command_name: str) -> str:
            for rec in manifest.get("commands", []):
                if rec.get("name") == command_name:
                    return rec.get("report")
            raise KeyError(command_name)

        mutate_manifest("dirty_source", lambda r, p, m: m["source"].__setitem__("dirty", "true"), "dirty-tree")
        mutate_manifest("dirty_harness", lambda r, p, m: m["harness"].__setitem__("dirty", "true"), "dirty-tree")
        mutate_manifest("dirty_sibling", lambda r, p, m: m["tnswire"].__setitem__("dirty", "true"), "dirty-tree")

        # Live dirty-tree check: an untracked file inside measured paths must reject promotion.
        probe = ROOT / "bench" / ".provenance-dirty-probe.tmp"
        probe_manifest = manifest_path
        probe_failures = []
        try:
            probe.write_text("temporary provenance rejection probe\n", encoding="utf-8")
            probe_failures, _ = verify_baseline(
                probe_manifest, expected_frozen_rev=expected_frozen_rev, expected_wire_pin=expected_wire_pin,
                check_sidecar=False, check_current_tree=True, data_root=ROOT, compare_bin=None,
            )
        finally:
            probe.unlink(missing_ok=True)
        matched = [f for f in probe_failures if "dirty-tree" in f]
        results.append({
            "case": "current_tree_dirty_live",
            "expected_rejection": "dirty-tree",
            "rejected": bool(probe_failures),
            "matched_expected_reason": bool(matched),
            "passed": bool(probe_failures) and bool(matched),
            "failure_sample": probe_failures[:5],
        })

        mutate_manifest(
            "wire_pin_differs",
            lambda r, p, m: None,
            "wire-pin",
            verify_kwargs={"expected_wire_pin": "0000000000000000000000000000000000000000"},
        )
        mutate_manifest(
            "engine_revision_differs_from_frozen_base",
            lambda r, p, m: m.setdefault("contract", {}).__setitem__("frozen_base_sha", "050d1fe"),
            "engine-delta",
            verify_kwargs={"expected_frozen_rev": "050d1fe"},
        )

        def mutate_workload(root: pathlib.Path, mpath: pathlib.Path, manifest: dict) -> None:
            rel_report = report_rel_of(manifest, "quick_default_2")
            path = root / rel_report
            report = json.loads(path.read_text(encoding="utf-8"))
            report["samples"][0]["ops"] = 9999
            path.write_text(json.dumps(report), encoding="utf-8")
            update_report_artifact(manifest, rel_report, path)
        mutate_manifest("workload_differs", mutate_workload, "workload-mismatch")

        def mutate_missing_report(root: pathlib.Path, mpath: pathlib.Path, manifest: dict) -> None:
            rel_report = report_rel_of(manifest, "quick_default_2")
            (root / rel_report).unlink()
            manifest["artifacts"] = [i for i in manifest.get("artifacts", []) if i.get("path") != rel_report]
        mutate_manifest("missing_report", mutate_missing_report, "missing-report")

        def mutate_failed_report(root: pathlib.Path, mpath: pathlib.Path, manifest: dict) -> None:
            for rec in manifest.get("commands", []):
                if rec.get("name") == "quick_instrumented_2":
                    rec["exit_code"] = 1
        mutate_manifest("failed_report", mutate_failed_report, "failed-report")

        def mutate_failed_checksum(root: pathlib.Path, mpath: pathlib.Path, manifest: dict) -> None:
            rel_report = report_rel_of(manifest, "quick_default_3")
            path = root / rel_report
            report = json.loads(path.read_text(encoding="utf-8"))
            report["samples"][0]["checksum"]["ok"] = False
            report["samples"][0]["checksum"]["observed"] = "dead"
            path.write_text(json.dumps(report), encoding="utf-8")
            update_report_artifact(manifest, rel_report, path)
        mutate_manifest("failed_checksum", mutate_failed_checksum, "failed-report")

        def mutate_harness_revision(root: pathlib.Path, mpath: pathlib.Path, manifest: dict) -> None:
            rel_report = report_rel_of(manifest, "quick_default_1")
            path = root / rel_report
            report = json.loads(path.read_text(encoding="utf-8"))
            report["manifest"]["harness"]["revision"] = "19fc6c9"
            path.write_text(json.dumps(report), encoding="utf-8")
            update_report_artifact(manifest, rel_report, path)
        mutate_manifest("harness_revision_differs", mutate_harness_revision, "harness-revision")

        def mutate_artifact_tamper(root: pathlib.Path, mpath: pathlib.Path, manifest: dict) -> None:
            rel_report = report_rel_of(manifest, "quick_default_1")
            path = root / rel_report
            path.write_text(path.read_text(encoding="utf-8") + " ", encoding="utf-8")
        mutate_manifest("artifact_tamper", mutate_artifact_tamper, "checksum: sha256 mismatch")

        root, mpath = copy_case("sidecar_tamper")
        (mpath.with_suffix(".sha256")).write_text("0" * 64 + "  altered\n", encoding="utf-8")
        failures, _ = verify_baseline(mpath, expected_frozen_rev=expected_frozen_rev, expected_wire_pin=expected_wire_pin, check_sidecar=True, check_current_tree=True, data_root=root)
        matched = [f for f in failures if "sidecar" in f]
        results.append({
            "case": "sidecar_tamper",
            "expected_rejection": "sidecar",
            "rejected": bool(failures),
            "matched_expected_reason": bool(matched),
            "passed": bool(failures) and bool(matched),
            "failure_sample": failures[:5],
        })
    finally:
        shutil.rmtree(temp, ignore_errors=True)
    return {
        "schema": 1,
        "kind": "trixdb.wave1.performance-rejection-tests",
        "generated_at_utc": utc_now(),
        "all_cases_rejected_as_expected": all(r["passed"] for r in results),
        "cases_tested": len(results),
        "cases_passed": sum(1 for r in results if r["passed"]),
        "results": results,
    }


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
        "frozen_base_sha": FROZEN_BASE_REV,
        "reviewed_build_only_deltas": [],
        "seed": DEFAULT_SEED,
        "seed_hex": "0x" + DEFAULT_SEED_HEX,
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
    sidecar = out_dir / "baseline-manifest.sha256"
    manifest["artifacts"] = artifact_list(out_dir)
    manifest_path.write_text(json.dumps(manifest, indent=1), encoding="utf-8")
    sidecar.write_text(f"{sha256_file(manifest_path)}  {manifest_path.relative_to(ROOT).as_posix()}\n", encoding="utf-8")

    # Verify provenance before promotion; a rejected run must not be promoted.
    failures, provenance = verify_baseline(
        manifest_path,
        expected_frozen_rev=FROZEN_BASE_REV,
        expected_wire_pin=EXPECTED_WIRE_PIN,
        check_sidecar=True,
        check_current_tree=True,
        compare_bin=str(compare_bin),
    )
    if failures:
        print("error: baseline provenance verification rejected promotion:", file=sys.stderr)
        for f in failures:
            print(f"  {f}", file=sys.stderr)
        return 1
    provenance_path = out_dir / "provenance.json"
    provenance_path.write_text(json.dumps(provenance, indent=1), encoding="utf-8")

    rejection_tests = make_rejection_tests(
        manifest_path,
        expected_frozen_rev=FROZEN_BASE_REV,
        expected_wire_pin=EXPECTED_WIRE_PIN,
    )
    rejection_path = out_dir / "rejection-tests.json"
    rejection_path.write_text(json.dumps(rejection_tests, indent=1), encoding="utf-8")
    if not rejection_tests["all_cases_rejected_as_expected"]:
        print("error: provenance rejection tests did not all reject as expected", file=sys.stderr)
        for r in rejection_tests["results"]:
            if not r["passed"]:
                print(f"  {r['case']}: {r}", file=sys.stderr)
        return 1

    verification_path = out_dir / "verification.json"
    verification_summary = {
        "schema": 1,
        "kind": "trixdb.wave1.performance-verification",
        "promotion_decision": provenance["promotion_decision"],
        "failures": provenance["failures"],
        "frozen_base_revision": provenance["frozen_base"]["resolved_revision"],
        "frozen_base_engine_tree_sha256": provenance["frozen_base"]["engine_tree_sha256"],
        "measured_engine_tree_sha256": provenance["current_tree"]["engine_tree_sha256"],
        "measured_engine_paths_delta_from_frozen": provenance["frozen_base"]["reviewed_build_only_deltas"],
        "measured_harness_tree_sha256": provenance["current_tree"]["harness_tree_sha256"],
        "current_measured_paths_clean": provenance["current_tree"]["clean_measured_paths"],
        "wire_pin": provenance["wire_pin"],
        "binaries": provenance["binaries"],
        "workload_identity": provenance["workload_identity"],
        "lock_timing_distinction": provenance["lock_timing_distinction"],
        "report_validation": manifest["verification"],
        "rejection_tests": {
            "file": rel(rejection_path),
            "cases_tested": rejection_tests["cases_tested"],
            "cases_passed": rejection_tests["cases_passed"],
            "all_cases_rejected_as_expected": rejection_tests["all_cases_rejected_as_expected"],
        },
        "provenance_file": rel(provenance_path),
    }
    verification_path.write_text(json.dumps(verification_summary, indent=1), encoding="utf-8")
    manifest["verification"]["provenance"] = {
        "file": rel(provenance_path),
        "verification_file": rel(verification_path),
        "promotion_decision": provenance["promotion_decision"],
        "frozen_engine_tree_sha256": provenance["frozen_base"]["engine_tree_sha256"],
        "measured_engine_tree_sha256": provenance["current_tree"]["engine_tree_sha256"],
        "measured_engine_paths_delta_from_frozen": provenance["frozen_base"]["reviewed_build_only_deltas"],
        "measured_harness_tree_sha256": provenance["current_tree"]["harness_tree_sha256"],
        "clean_measured_paths": provenance["current_tree"]["clean_measured_paths"],
        "wire_pin_matches_clean_expected": provenance["wire_pin"]["matches_expected_clean_pin"],
        "rejection_tests": verification_summary["rejection_tests"],
    }
    manifest["artifacts"] = artifact_list(out_dir)
    manifest_path.write_text(json.dumps(manifest, indent=1), encoding="utf-8")
    sidecar.write_text(f"{sha256_file(manifest_path)}  {manifest_path.relative_to(ROOT).as_posix()}\n", encoding="utf-8")
    final_failures, final_provenance = verify_baseline(
        manifest_path,
        expected_frozen_rev=FROZEN_BASE_REV,
        expected_wire_pin=EXPECTED_WIRE_PIN,
        check_sidecar=True,
        check_current_tree=True,
        compare_bin=str(compare_bin),
    )
    if final_failures:
        print("error: final baseline verification failed:", file=sys.stderr)
        for f in final_failures:
            print(f"  {f}", file=sys.stderr)
        return 1
    print(f"wrote {manifest_path} ({len(manifest['artifacts'])} artifacts)")
    print(
        "provenance accepted:",
        f"engine_tree={final_provenance['current_tree']['engine_tree_sha256']}",
        f"frozen_engine_tree={final_provenance['frozen_base']['engine_tree_sha256']}",
        f"harness_tree={final_provenance['current_tree']['harness_tree_sha256']}",
        f"wire_pin={final_provenance['wire_pin']['sibling_head']}",
        f"rejection_tests={rejection_tests['cases_passed']}/{rejection_tests['cases_tested']}",
    )
    return 0


def verify(args: argparse.Namespace) -> int:
    manifest_path = pathlib.Path(args.manifest).resolve()
    failures, provenance = verify_baseline(
        manifest_path,
        expected_frozen_rev=args.frozen_engine_rev,
        expected_wire_pin=args.expected_wire_pin,
        check_sidecar=True,
        check_current_tree=True,
        compare_bin=args.compare_bin,
    )
    if failures:
        for f in failures:
            print(f"FAIL: {f}", file=sys.stderr)
        print(f"REJECTED: {len(failures)} provenance/report failure(s); promotion is not allowed", file=sys.stderr)
        return 1
    print(f"ok: manifest sha256 matches sidecar; {len(provenance['artifact_digests']['reports'])} reports verified")
    print(f"ok: engine tree {provenance['current_tree']['engine_tree_sha256']} == frozen base {provenance['frozen_base']['engine_tree_sha256']} ({provenance['frozen_base']['resolved_revision']})")
    print(f"ok: harness tree {provenance['current_tree']['harness_tree_sha256']} matches measured reports; measured paths clean={provenance['current_tree']['clean_measured_paths']}")
    print(f"ok: wire pin {provenance['wire_pin']['sibling_head']} clean={not provenance['wire_pin']['sibling_dirty']} matches={provenance['wire_pin']['matches_expected_clean_pin']}")
    print(f"ok: workload signature quick={provenance['workload_identity']['quick_workload_signature_sha256']} representative={provenance['workload_identity']['representative_workload_signature_sha256']}")
    print("ok: publication lock held is counts.publication_lock_duration_ns (Stage::Publication span); lock acquisition wait is unavailable separately")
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
    v.add_argument("--compare-bin", default=None)
    v.add_argument("--frozen-engine-rev", default=FROZEN_BASE_REV)
    v.add_argument("--expected-wire-pin", default=EXPECTED_WIRE_PIN)
    v.set_defaults(func=verify)
    args = ap.parse_args()
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())

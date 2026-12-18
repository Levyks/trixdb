"""Summarize a Campaign 3 baseline evidence directory into tables.

    python -B bench/campaign3/analyze.py review/evidence/campaign3/<run>

Writes, beside the raw data:
  summary/patterns.md, patterns.csv   query-pattern latency and allocations, run-to-run spread
  summary/layers.md, layers.csv       layer grid (same work at each engine layer)
  summary/engines.md                  application mix against SQLite
  summary/alloc-sites.md              top allocation sites per pattern (dhat)
  summary/cpu-hotspots.md             top functions per pattern (samply), when profiles exist
Nothing here interprets the numbers; observations live in the run README.
"""

import csv
import gzip
import json
import os
import statistics
import sys
from collections import Counter, defaultdict

ROOT = sys.argv[1]
OUT = os.path.join(ROOT, "summary")
os.makedirs(OUT, exist_ok=True)


def load(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def us(ns):
    return "" if ns is None else f"{ns / 1000:,.1f}"


def num(v, digits=0):
    if v is None:
        return ""
    return f"{v:,.{digits}f}"


def md_table(header, rows):
    lines = ["| " + " | ".join(header) + " |", "|" + "|".join("---" for _ in header) + "|"]
    lines += ["| " + " | ".join(str(c) for c in row) + " |" for row in rows]
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------- patterns
def patterns():
    lat = os.path.join(ROOT, "latency")
    runs = {}
    for name in sorted(os.listdir(lat)) if os.path.isdir(lat) else []:
        if name.endswith(".json"):
            runs[name[:-5]] = load(os.path.join(lat, name))
    if not runs:
        return
    key = lambda s: (s["dialect"], s["mode"], s["pattern"])
    by_run = {run: {key(s): s for s in report["samples"]} for run, report in runs.items()}
    rows = []
    csv_rows = []
    for run, report in runs.items():
        for s in report["samples"]:
            h = s.get("latency") or {}
            csv_rows.append({
                "run": run, "backend": report["backend"], "dialect": s["dialect"], "mode": s["mode"],
                "pattern": s["pattern"], "family": s["family"], "iters": s["iters"],
                "rows_per_op": s["rows_per_op"], "p50_ns": h.get("p50_ns"), "p95_ns": h.get("p95_ns"),
                "p99_ns": h.get("p99_ns"), "max_ns": h.get("max_ns"), "ops_per_sec": s.get("ops_per_sec"),
                "allocs_per_op": s.get("allocs_per_op"), "bytes_per_op": s.get("bytes_per_op"),
                "high_water_bytes": s.get("high_water_bytes"), "error": s.get("error") or "",
            })
    with open(os.path.join(OUT, "patterns.csv"), "w", newline="", encoding="utf-8") as f:
        writer = csv.DictWriter(f, fieldnames=list(csv_rows[0].keys()))
        writer.writeheader()
        writer.writerows(csv_rows)

    md = ["# Query patterns\n",
          "Latency per execution (microseconds), allocations per execution, rows drained per execution. "
          "`n` is the number of timed executions; a pattern stops at its time budget, so slow shapes have fewer. "
          "p99 is only meaningful for n >= 1000. `spread` is the ratio of the two memory runs' p50 (1.00 = identical).\n"]
    for backend_runs in (["patterns-memory-1", "patterns-memory-2"], ["patterns-file"]):
        present = [r for r in backend_runs if r in runs]
        if not present:
            continue
        first = present[0]
        md.append(f"\n## {runs[first]['backend']} backend ({', '.join(present)})\n")
        table = []
        for s in runs[first]["samples"]:
            h = s.get("latency") or {}
            spread = ""
            if len(present) > 1:
                other = by_run[present[1]].get(key(s))
                if other and other.get("latency") and h.get("p50_ns"):
                    spread = f"{other['latency']['p50_ns'] / h['p50_ns']:.2f}"
            table.append([
                s["dialect"], s["mode"], s["pattern"], s["iters"], num(s["rows_per_op"], 1),
                us(h.get("p50_ns")), us(h.get("p95_ns")), us(h.get("p99_ns")), us(h.get("max_ns")),
                num(s.get("allocs_per_op")), num((s.get("bytes_per_op") or 0) / 1024, 1) if s.get("bytes_per_op") is not None else "",
                num((s.get("high_water_bytes") or 0) / 1024, 0) if s.get("high_water_bytes") is not None else "",
                spread, (s.get("error") or "")[:80],
            ])
        md.append(md_table(["dialect", "mode", "pattern", "n", "rows/op", "p50 us", "p95 us", "p99 us", "max us",
                            "allocs/op", "KiB/op", "peak KiB", "spread", "error"], table))

    # Dialect and mode contrasts on the first memory run.
    if "patterns-memory-1" in runs:
        base = by_run["patterns-memory-1"]
        md.append("\n## Contrasts (memory run 1)\n\n"
                  "`mysql/oracle` is MySQL p50 over Oracle p50 for the same pattern and mode; "
                  "`prepared/text` is prepared p50 over text p50 in the same dialect.\n")
        names = sorted({k[2] for k in base})
        table = []
        for name in names:
            row = [name]
            for mode in ("text", "prepared"):
                o, m = base.get(("oracle", mode, name)), base.get(("mysql", mode, name))
                if o and m and o.get("latency") and m.get("latency"):
                    row.append(f"{m['latency']['p50_ns'] / o['latency']['p50_ns']:.2f}")
                else:
                    row.append("")
            for dialect in ("oracle", "mysql"):
                t, p = base.get((dialect, "text", name)), base.get((dialect, "prepared", name))
                if t and p and t.get("latency") and p.get("latency"):
                    row.append(f"{p['latency']['p50_ns'] / t['latency']['p50_ns']:.2f}")
                else:
                    row.append("")
            table.append(row)
        md.append(md_table(["pattern", "mysql/oracle text", "mysql/oracle prepared",
                            "prepared/text oracle", "prepared/text mysql"], table))
    with open(os.path.join(OUT, "patterns.md"), "w", encoding="utf-8") as f:
        f.write("".join(md))


# ---------------------------------------------------------------- layers
def layers():
    rows = []
    for folder in ("layers", "instrument"):
        path = os.path.join(ROOT, folder)
        if not os.path.isdir(path):
            continue
        for name in sorted(os.listdir(path)):
            if not name.endswith(".json"):
                continue
            report = load(os.path.join(path, name))
            for s in report.get("samples", []):
                h = s.get("latency") or {}
                ops = max(1, (s.get("ops") or 0) * max(1, s.get("threads") or 1))
                counters = s.get("counters") or {}
                rows.append({
                    "report": f"{folder}/{name}", "layer": s.get("layer"), "workload": s.get("workload"),
                    "variant": s.get("variant"), "threads": s.get("threads"), "ops": s.get("ops"),
                    "rows": s.get("rows"), "p50_ns": h.get("p50_ns"), "p99_ns": h.get("p99_ns"),
                    "ops_per_sec": s.get("achieved_ops_per_s"),
                    "allocs_per_op": None if s.get("allocs") is None else s["allocs"] / ops,
                    "bytes_per_op": None if s.get("bytes") is None else s["bytes"] / ops,
                    "high_water": s.get("high_water"), "errors": s.get("errors"),
                    "stages_ns_per_op": "; ".join(
                        f"{st['phase']} {st['nanos'] / ops:,.0f}"
                        for st in sorted(counters.get("stages") or [], key=lambda st: -st["nanos"])
                    ),
                    "plan": "; ".join(
                        f"{k}={v}" for k, v in (counters.get("plan") or {}).items() if v
                    ),
                })
    if not rows:
        return
    with open(os.path.join(OUT, "layers.csv"), "w", newline="", encoding="utf-8") as f:
        writer = csv.DictWriter(f, fieldnames=list(rows[0].keys()))
        writer.writeheader()
        writer.writerows(rows)
    md = ["# Layer grid\n",
          "Each workload is the same logical work measured at each engine layer (Redb, OrderedKv, Transaction, "
          "RowStore, Physical, Session, Wire). Latency in microseconds per operation; allocations per operation. "
          "Grid runs use 200 ops/thread, so p99 is indicative only. Instrumented rows carry probe overhead.\n"]
    current = None
    table = []
    stage_rows = []
    for r in rows:
        if r["report"] != current:
            if table:
                md.append(md_table(["layer", "workload", "variant", "thr", "ops", "p50 us", "p99 us",
                                    "ops/s", "allocs/op", "KiB/op", "peak KiB"], table))
                table = []
            current = r["report"]
            md.append(f"\n## {current}\n\n")
        table.append([r["layer"], r["workload"], r["variant"], r["threads"], r["ops"], us(r["p50_ns"]),
                      us(r["p99_ns"]), num(r["ops_per_sec"]), num(r["allocs_per_op"]),
                      num((r["bytes_per_op"] or 0) / 1024, 1) if r["bytes_per_op"] is not None else "",
                      num((r["high_water"] or 0) / 1024) if r["high_water"] is not None else ""])
        if r["stages_ns_per_op"]:
            stage_rows.append([r["layer"], r["workload"], r["variant"], r["stages_ns_per_op"][:400],
                               r["plan"][:300]])
    if table:
        md.append(md_table(["layer", "workload", "variant", "thr", "ops", "p50 us", "p99 us",
                            "ops/s", "allocs/op", "KiB/op", "peak KiB"], table))
    if stage_rows:
        md.append("\n## Engine stage time per operation (instrumented build)\n\n"
                  "Nanoseconds per operation spent in each instrumented phase, largest first, and the "
                  "non-zero plan counters (which access paths and caches the statements used).\n\n")
        md.append(md_table(["layer", "workload", "variant", "stages (ns/op)", "plan counters"], stage_rows))
    with open(os.path.join(OUT, "layers.md"), "w", encoding="utf-8") as f:
        f.write("".join(md))


# ---------------------------------------------------------------- engines
def engines():
    path = os.path.join(ROOT, "engines", "sqlite_vs_trixdb.json")
    if not os.path.exists(path):
        return
    report = load(path)
    md = ["# Application mix against SQLite\n",
          "From `sqlite_vs_trixdb` (bench/README.md): the same workloads on each engine, every result "
          "checksummed against an independent model. Per-operation p50 in microseconds; `trixdb/sqlite` is "
          "TrixDB p50 over SQLite p50 on the same backend (above 1 means TrixDB is slower). File backends are "
          "durable (redb immediate vs SQLite WAL FULL).\n\n"]
    engines_order = ["trixdb-memory", "sqlite-memory", "trixdb-file", "sqlite-file"]
    table = []
    for w in report.get("workloads", []):
        cells = [w["name"]]
        for engine in engines_order:
            e = (w.get("engines") or {}).get(engine) or {}
            p50 = (e.get("us_per_op") or {}).get("p50")
            flag = " FAILED" if e.get("failed") else (" MISMATCH" if e.get("mismatch") else "")
            cells.append((f"{p50:,.1f}" if p50 is not None else "") + flag)
        ratio = w.get("ratio_p50") or {}
        cells.append(f"{ratio['memory']:.2f}" if ratio.get("memory") is not None else "")
        cells.append(f"{ratio['file']:.2f}" if ratio.get("file") is not None else "")
        table.append(cells)
    md.append(md_table(["workload"] + [f"{e} p50 us" for e in engines_order]
                       + ["trixdb/sqlite memory", "trixdb/sqlite file"], table))
    with open(os.path.join(OUT, "engines.md"), "w", encoding="utf-8") as f:
        f.write("".join(md))


# ---------------------------------------------------------------- alloc sites
SKIP_FRAMES = ("alloc::", "dhat::", "core::", "std::", "hashbrown::", "<alloc::", "<core::",
               "__rust", "rust_alloc", "<dhat", "<std::", "smallvec::", "<smallvec")


def frame_label(frame):
    # dhat frames look like "0x7ff...: function (file:line:col)".
    text = frame.split(": ", 1)[1] if ": " in frame else frame
    return text.strip()


def alloc_sites():
    base = os.path.join(ROOT, "alloc-sites")
    if not os.path.isdir(base):
        return
    md = ["# Allocation sites (dhat)\n",
          "Memory backend, prepared statements, 20 warmup + 200 timed executions, heap profiled after the "
          "dataset load. Each table lists the call sites with the most allocations; `site` is the first frame "
          "outside the allocator and standard library, `via` the next distinct engine frame. Counts cover all "
          "220 executions.\n"]
    for name in sorted(os.listdir(base)):
        heap = os.path.join(base, name, "dhat-heap.json")
        if not os.path.exists(heap):
            md.append(f"\n## {name}\n\nno dhat-heap.json (see run.log)\n")
            continue
        data = load(heap)
        ftbl = data["ftbl"]
        sites = Counter()
        site_bytes = Counter()
        total_blocks = total_bytes = 0
        for pp in data["pps"]:
            frames = [frame_label(ftbl[i]) for i in pp["fs"]]
            engine = [f for f in frames if not f.startswith(SKIP_FRAMES) and "[unknown]" not in f]
            site = engine[0] if engine else (frames[0] if frames else "?")
            via = engine[1] if len(engine) > 1 else ""
            sites[(site, via)] += pp["tbk"]
            site_bytes[(site, via)] += pp["tb"]
            total_blocks += pp["tbk"]
            total_bytes += pp["tb"]
        md.append(f"\n## {name}\n\nTotal {total_blocks:,} allocations, {total_bytes / 1024:,.0f} KiB "
                  f"({total_blocks / 220:,.0f} allocations per execution).\n\n")
        table = []
        for (site, via), blocks in sites.most_common(15):
            table.append([f"{blocks:,}", f"{100 * blocks / max(1, total_blocks):.1f}%",
                          f"{site_bytes[(site, via)] / 1024:,.0f}", site[:120], via[:100]])
        md.append(md_table(["allocs", "share", "KiB", "site", "via"], table))
    with open(os.path.join(OUT, "alloc-sites.md"), "w", encoding="utf-8") as f:
        f.write("".join(md))


# ---------------------------------------------------------------- cpu hotspots
def cpu():
    base = os.path.join(ROOT, "cpu")
    if not os.path.isdir(base):
        return
    files = sorted(n for n in os.listdir(base) if n.endswith(".json.gz"))
    if not files:
        return
    own = {}
    own_path = os.path.join(base, "query_patterns.symbols.json")
    if os.path.exists(own_path):
        own = load(own_path)
    md = ["# CPU hotspots (samply)\n",
          "Sampled call stacks at 4 kHz while one pattern loops for 10 s (prepared statements). Each sample "
          "is weighted by the CPU time its thread used since the previous sample, so idle and blocked threads "
          "count only while they run; samples under the dataset `load` are dropped. `self` is CPU time in the "
          "function itself, `total` with everything it calls, both as a share of the pattern's CPU time. "
          "TrixDB frames are named from the build's PDB (`cpu/query_patterns.symbols.json`, written by "
          "`symbolize_cpu.py`); inlined callees are attributed to the function they were inlined into.\n"]
    if not own:
        md.append("\n**query_patterns.symbols.json is missing: TrixDB frames show as `fun_<rva>`.**\n")
    for name in files:
        try:
            md.append(cpu_profile(os.path.join(base, name), name[:-8], own))
        except Exception as error:  # keep going: one bad profile must not hide the others
            md.append(f"\n## {name[:-8]}\n\ncould not analyze: {error!r}\n")
    with open(os.path.join(OUT, "cpu-hotspots.md"), "w", encoding="utf-8") as f:
        f.write("".join(md))


def symbol_table(syms_path):
    """samply's sidecar: debug name -> sorted (rva, size, name) entries."""
    if not os.path.exists(syms_path):
        return {}
    syms = load(syms_path)
    strings = syms.get("string_table", [])
    table = {}
    for lib in syms.get("data", []):
        entries = sorted((s["rva"], s.get("size", 0), strings[s["symbol"]]) for s in lib.get("symbol_table", []))
        table[lib.get("debug_name")] = entries
    return table


def lookup(entries, address):
    import bisect
    i = bisect.bisect_right(entries, (address, float("inf"), "")) - 1
    if i >= 0:
        rva, size, name = entries[i]
        if size == 0 or address < rva + size:
            return name
    return None


def cpu_profile(path, label, own):
    with gzip.open(path, "rt", encoding="utf-8") as f:
        profile = json.load(f)
    symbols = symbol_table(path[:-len(".json.gz")] + ".json.syms.json")
    libs = profile.get("libs", [])
    own_names = own.get("names", {}) if own and any(
        lib.get("breakpadId") == own.get("breakpad_id") for lib in libs) else {}
    self_cpu, total_cpu = Counter(), Counter()
    kept = 0
    for thread in profile.get("threads", []):
        strings = thread.get("stringArray") or []
        funcs, frames, stacks = thread["funcTable"], thread["frameTable"], thread["stackTable"]
        resources = thread.get("resourceTable", {})
        samples = thread["samples"]
        frame_cache, stack_cache = {}, {}

        def frame_name(frame):
            if frame in frame_cache:
                return frame_cache[frame]
            func = frames["func"][frame]
            address = frames["address"][frame]
            resource = funcs["resource"][func]
            lib = libs[resources["lib"][resource]] if resource is not None and resource >= 0 else {}
            name = None
            if address is not None and address >= 0:
                if lib.get("name") == own.get("module"):
                    name = own_names.get(f"{address:x}")
                if name is None:
                    name = lookup(symbols.get(lib.get("debugName")) or [], address)
            if name is None:
                name = strings[funcs["name"][func]]
            if name.startswith(("fun_", "0x")):  # no public symbol: say which module it is in
                name = f"{lib.get('name', '?')}!{name}"
            frame_cache[frame] = name
            return name

        def stack_names(stack):
            if stack not in stack_cache:
                out, s = [], stack
                while s is not None:
                    out.append(frame_name(stacks["frame"][s]))
                    s = stacks["prefix"][s]
                stack_cache[stack] = out
            return stack_cache[stack]

        cpu_delta = samples.get("threadCPUDelta") or [1] * len(samples["stack"])
        for stack, used in zip(samples["stack"], cpu_delta):
            if stack is None or not used:
                continue
            names = stack_names(stack)
            if any(n.startswith("query_patterns::load") for n in names):
                continue
            kept += used
            self_cpu[names[0]] += used
            for n in set(names):
                total_cpu[n] += used
    if not kept:
        return f"\n## {label}\n\nno CPU samples outside the load\n"
    md = [f"\n## {label}\n\n{kept / 1e6:,.2f} s of CPU time.\n\n"]
    rows = [[f"{100 * c / kept:.1f}%", n[:160]] for n, c in self_cpu.most_common(15)]
    md.append("**Self time**\n\n" + md_table(["self", "function"], rows))
    skip = ("std::", "core::", "alloc::", "query_patterns::", "main", "__scrt", "BaseThreadInitThunk",
            "RtlUserThreadStart", "invoke_main")
    interesting = [(n, c) for n, c in total_cpu.most_common(400)
                   if n.startswith(("trixdb", "sqlparser", "redb", "tnswire", "<trixdb", "<sqlparser", "<redb"))
                   and not n.startswith(skip)][:20]
    rows = [[f"{100 * c / kept:.1f}%", n[:160]] for n, c in interesting]
    md.append("\n**Inclusive time, engine functions**\n\n" + md_table(["total", "function"], rows))
    return "".join(md)


for section in (patterns, layers, engines, alloc_sites, cpu):
    try:
        section()
        print(f"{section.__name__}: ok")
    except Exception as error:
        print(f"{section.__name__}: FAILED {error!r}")

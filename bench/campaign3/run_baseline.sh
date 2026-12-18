#!/usr/bin/env bash
# Campaign 3 baseline measurements: run on a quiet host, from the repository
# root, after building the four binary sets (see README in the evidence dir).
#
#   bash bench/campaign3/run_baseline.sh review/evidence/campaign3/<run-name>
#
# Every step writes into the evidence directory and appends `<step> <exit>` to
# status.txt; a failed step does not stop the others. STEPS selects groups to
# rerun (default all): STEPS="alloc" bash bench/campaign3/run_baseline.sh <dir>
#   patterns layers instrument engines alloc
set -u
OUT=${1:?usage: run_baseline.sh <evidence dir>}
mkdir -p "$OUT"/{latency,layers,instrument,engines,alloc-sites,cpu,logs}
STATUS="$OUT/status.txt"
B=bench/target
step() { name=$1; shift; echo "== $name $(date -Is)"; "$@" > "$OUT/logs/$name.log" 2>&1; echo "$name $?" >> "$STATUS"; }
want() { [ -z "${STEPS:-}" ] || [[ " $STEPS " == *" $1 "* ]]; }
abs() { python -c "import os,sys;print(os.path.abspath(sys.argv[1]))" "$1"; }

# 1. Query patterns: latency percentiles and allocations per execution.
if want patterns; then
step patterns-memory-1 $B/release/query_patterns.exe --backend memory --out "$(abs "$OUT/latency/patterns-memory-1.json")"
step patterns-memory-2 $B/release/query_patterns.exe --backend memory --out "$(abs "$OUT/latency/patterns-memory-2.json")"
step patterns-file $B/release/query_patterns.exe --backend file --out "$(abs "$OUT/latency/patterns-file.json")"
fi

# 2. Layer grid: the same work measured at each engine layer, every non-heavy grid point.
if want layers; then
step layers-file $B/release/layer_baseline.exe --grid-all --ops 200 --out "$(abs "$OUT/layers/layers-file-grid.json")"
step layers-memory $B/release/layer_baseline.exe --backend memory --quick --ops 200 --out "$(abs "$OUT/layers/layers-memory-quick.json")"
fi

# 3. Stage timings inside the engine (instrumented build; timings inflated by the probes).
want instrument && step instrument-quick $B/instrument/release/layer_baseline.exe --quick --ops 200 --out "$(abs "$OUT/instrument/layers-file-quick-instrumented.json")"

# 4. Application mix against SQLite (same work, checksummed against an independent model).
want engines && step engines $B/release/sqlite_vs_trixdb.exe --out "$(abs "$OUT/engines/sqlite_vs_trixdb.json")"

# 5. Allocation sites (dhat build with debug info, so frames carry full names; not a timing
# build). One heap profile per pattern and dialect.
want alloc && for dialect in oracle mysql; do
  for pattern in pk_point secondary_eq pk_range_100 in_list_10 group_by_status join_group_region left_join_3 top_n_sort scalar_subquery lob_read_100k insert_commit insert_100_commit upsert_commit; do
    dir="$OUT/alloc-sites/$dialect-$pattern"
    mkdir -p "$dir"
    exe=$(abs $B/dhat/release/query_patterns.exe)
    ( cd "$dir" && step_out="$(cygpath -w "$(pwd)")\\run.json" && "$exe" --backend memory --dialect "$dialect" --mode prepared --filter "$pattern" --iters 200 --warmup 20 --out "$step_out" > run.log 2>&1 )
    echo "alloc-$dialect-$pattern $?" >> "$STATUS"
  done
done
echo "== done $(date -Is)"

# Reproduce this review

Run from the TrixDB root. The diagnostics form their own Cargo workspace. No production dependencies, source edits or user databases are required for experiments. Use a normal sibling checkout of tnswire for root and wire builds, and sybil for DbSaci checks. The relative sibling links in the report assume that layout. All Cargo build/test/run commands below use the [repository watchdog](../roadmap/check.py).

Measured on Windows x86_64 MSVC, AMD Ryzen 7 8700F, rustc 1.98.0, Python 3.14.6, python-oracledb 4.0.2 thin. Source revisions are recorded in [README](README.md). Use a quiet machine, run benchmarks sequentially, and keep raw results with the source revision.

## Baseline verification

| Gate | Independent result |
|---|---|
| TrixDB default workspace | 529 passed, 1 ignored (`scan_ablation`) |
| trixdb with tns | 39 passed, including oracle-rs, Python thin, ODP.NET managed and JDBC Thin, no skip message in the uncaptured log |
| SQL with test-support | 445 passed, 1 ignored |
| Storage recovery matrix with fault injection | 13 passed, including subprocess crash/replay cases |
| tnswire default / no default features | 85 passed each |
| DbSaci library and translation goldens against local tnswire | 76 + 2 passed |
| Default workspace strict Clippy and formatting | Passed |
| Packaging the trixdb facade locally | Failed on missing dependency version |

The suites overlap. No combined pass total is meaningful. The historical strict-lint matrix, Linux CI, full DbSaci backend corpora, Oracle server benchmark, OCI behavior and hardware power loss were not independently verified here. The diagnostic workspace itself passed formatting and strict Clippy.

```powershell
python -B review/roadmap/check.py root 600 test --locked --workspace
python -B review/roadmap/check.py root 600 test --locked -p trixdb --features tns -- --nocapture
python -B review/roadmap/check.py root 600 test --locked -p trixdb-sql --features test-support
python -B review/roadmap/check.py root 300 test --locked -p trixdb-storage --features fault-injection --test recovery_matrix
python -B review/roadmap/check.py wire 360 test --locked
python -B review/roadmap/check.py wire 300 test --locked --no-default-features
python -B review/roadmap/check.py sybil 450 test --locked --lib --test translate_golden
python -B review/roadmap/check.py root 300 clippy --locked --workspace --all-targets -- -D warnings
python -B review/roadmap/check.py root 120 fmt --all --check
python -B review/roadmap/check.py root 120 package -p trixdb --locked --offline --no-verify
```

The last command is an expected local failure on the reviewed revision. It never publishes. Check the pinned wire API separately with `git -C ../tnswire show c5aa1d6:src/lib.rs` and compare it with `../sybil/src/backend.rs`.

## Reproduction binaries

```powershell
python -B review/roadmap/check.py root 360 run --release --locked --manifest-path review/release/Cargo.toml --target-dir target/shipcheck/build --bin probe
python -B review/roadmap/check.py root 360 run --release --locked --manifest-path review/release/Cargo.toml --target-dir target/shipcheck/build --bin cancel --features wire
python -B review/roadmap/check.py root 360 run --release --locked --manifest-path review/release/Cargo.toml --target-dir target/shipcheck/build --bin fixture
python -B review/roadmap/check.py root 360 run --release --locked --manifest-path review/release/Cargo.toml --target-dir target/shipcheck/build --bin cost --features counters
python -B review/roadmap/check.py root 120 fmt --manifest-path review/release/Cargo.toml --check
python -B review/roadmap/check.py root 300 clippy --locked --manifest-path review/release/Cargo.toml --target-dir target/shipcheck/build --release --all-features --all-targets --no-deps -- -D warnings
```

* [probe.rs](probe.rs) prints actual results, including wrong ones. A zero exit means the diagnostic ran. Compare with [probe.txt](probe.txt) and the intended invariants in the review. The same functional results reproduced with and without SQL test instrumentation. `split_snapshot` deliberately forces two timings. Convert to bounded test channels as described in finding B before using it as a post-fix gate. A corrected lock can block the old schedule. To isolate A, run just the two `run` calls and reopen section of main.
* [cancel.rs](cancel.rs) starts an ephemeral loopback listener and invokes [cancel.py](cancel.py) using Python with python-oracledb. It measures a count during execute and a second fetch after one prefetched match. Read [cancel.txt](cancel.txt) for the controls, client-cancel times, responses and reuse. The timer is a latency diagnostic. Use deterministic server-side progress checks for a regression test.
* [fixture.rs](fixture.rs) checks independent child inserts and indexed reads. [fixture.txt](fixture.txt) contains sorted per-round averages in nanoseconds. The seed timer is a single observation.
* [cost.rs](cost.rs) validates branch counts on all three paths and measures pending-write sensitivity. [cost.txt](cost.txt) includes round zero for warmup. Exclude it when computing medians.

## Benchmarks and tree experiment

```powershell
python -B review/release/compare.py
python -B review/release/tree_lab.py
$env:ENDGAME_OUT = Join-Path (Get-Location) 'target/shipcheck/endgame.json'
python -B review/roadmap/check.py bench 420 run --release --locked --bin endgame_trixdb
Remove-Item Env:ENDGAME_OUT
```

Run [compare.py](compare.py) before [tree_lab.py](tree_lab.py). Both invoke Cargo via the watchdog, offline, and need cached dependencies from the benchmark and root workspaces. They use the source layout of the reviewed commit. The slim comparison keeps the original benchmark driver and selected adapter code, changes SQLite's synchronous setting, removes unrelated adapters and uses the benchmark lock as input. Both scripts use normal Python assertions, so do not run with Python optimization enabled. They write scratch workspaces and results under `target/shipcheck/`. Each tree run leaves one build copy there for inspection. The tree script transforms the copied Rust source only.

[Pairs](pairs.csv) and [tree results](tree.csv) record all seven measured rounds. For bulk use `ops_per_sec` as rows/s. The v2 harness labels the operation unit as row but records latency once per batch at [bench_bulk_insert](../../bench/src/main.rs#L757). Bulk `mean_us` and `p95_us` therefore refer to a 100-row batch. For other workloads take the median of the seven `mean_us` entries per engine and workload. Compare checksums within each pair. The [TrixDB endgame run](endgame.json) is independent and uses different workload sizes and timing code.

To summarize the recorded runs from PowerShell on Windows, run the following from the repository root.

```powershell
@'
import csv, collections, statistics
for filename in ("pairs", "tree"):
    groups = collections.defaultdict(list)
    checks = collections.defaultdict(set)
    with open("review/release/" + filename + ".csv", newline="") as stream:
        for r in csv.DictReader(stream):
            name = r.get("engine", r.get("variant"))
            w = r["workload"]
            key = "ops_per_sec" if w == "bulk_insert" else "mean_us"
            groups[w, name].append(float(r[key]))
            checks[r["pair"], w].add(r["checksum"])
    assert len(checks) == 49 and all(len(v) == 1 for v in checks.values())
    assert len(groups) == (28 if filename == "pairs" else 14)
    for k, v in sorted(groups.items()):
        assert len(v) == 7
        print(k, round(statistics.median(v), 2))
'@ | python -B
```

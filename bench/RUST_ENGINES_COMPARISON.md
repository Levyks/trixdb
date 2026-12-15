# Pure-Rust Embedded SQL Benchmark Comparison (WSL2 Linux)

Head-to-head comparison of **TrixDB** against pure-Rust embedded SQL databases (**Turso**, **GlueSQL**, **Stoolap**) and **SQLite** (C reference), plus an allocator comparison (`glibc malloc` vs `mimalloc` vs `jemalloc`) for TrixDB.

## Environment & Methodology

- **Revision:** `a01a009` (post Goal 3 Pass 3)
- **Host:** Intel Core 7 250U (12 logical CPUs), WSL2 Linux 6.6.114 (Ubuntu 24.04.1 LTS), native ext4 filesystem (`~/trixdb-bench-run`, no `/mnt/c` I/O)
- **Toolchain:** `rustc 1.100.1` (`--release`)
- **Harness:** `trixdb-bench` (report schema v2 — verified typed row equality across all engines, independent-model state exports, **0 engine failures, 0 checksum mismatches**)
- **Crate versions:**
  - `trixdb` (workspace `a01a009`, backed by `redb 2.6.4`)
  - `turso 0.8.4` (`default-features = false`, async runtime bridged via current-thread Tokio)
  - `gluesql 0.21.0` (`gluesql_memory_storage`, `gluesql-redb-storage`)
  - `stoolap 0.5.2` (`default-features = false, features = ["parallel"]`)
  - `rusqlite 0.43.0` (`bundled` SQLite, C reference)
  - `tikv-jemallocator 0.6.1` / `mimalloc 0.1`
- **Shared allocator:** In the 10-engine head-to-head run, all engines execute inside the same binary under the same `jemalloc` global allocator (`--features jemalloc`).
- **Raw JSON artifacts:**
  - `bench/results-wsl-jemalloc.json` (all 10 engines on `jemalloc`)
  - `bench/results-wsl-glibc.json` (`trixdb-memory` & `trixdb-file` on glibc `malloc`)
  - `bench/results-wsl-mimalloc.json` (`trixdb-memory` & `trixdb-file` on `mimalloc`)

### Reproduction

```bash
# Head-to-head (all 10 engines on jemalloc)
cargo build --release --manifest-path bench/Cargo.toml --features jemalloc --bin trixdb-bench
./bench/target/release/trixdb-bench \
  --engines trixdb-memory,trixdb-file,turso-memory,turso-file,gluesql-memory,gluesql-redb,stoolap-memory,stoolap-file,sqlite-memory,sqlite-file \
  --out bench/results-wsl-jemalloc.json

# Allocator comparison on TrixDB
cargo build --release --manifest-path bench/Cargo.toml --bin trixdb-bench
./bench/target/release/trixdb-bench --engines trixdb-memory,trixdb-file --out bench/results-wsl-glibc.json

cargo build --release --manifest-path bench/Cargo.toml --features mimalloc --bin trixdb-bench
./bench/target/release/trixdb-bench --engines trixdb-memory,trixdb-file --out bench/results-wsl-mimalloc.json
```

---

## 1. In-Memory Engines (all on `jemalloc`)

Values show **ops/s** (higher is better) and **mean µs/op** (lower is better).

| Workload | **TrixDB** | **Turso** | **GlueSQL** | **Stoolap** | **SQLite** (C) |
|---|---:|---:|---:|---:|---:|
| `bulk_insert` | **174.5k** (573 µs) | 278.0k (360 µs) | 157.5k (635 µs) | 797.9k (125 µs) | 1,682.3k (59 µs) |
| `point_select` | **656.3k** (1.4 µs) | 121.0k (8.1 µs) | 100.3k (9.8 µs) | 2,008.0k (0.4 µs) | 1,809.1k (0.4 µs) |
| `range_scan_100` | **27.4k** (32.5 µs) | 26.9k (33.2 µs) | 1.1k (891.8 µs) | 64.9k (11.5 µs) | 60.5k (13.0 µs) |
| `index_branch_scan` | **28.9k** (21.1 µs) | 24.6k (28.4 µs) | 1.5k (651.6 µs) | 35.7k (8.6 µs) | 41.1k (12.1 µs) |
| `aggregate_group_by` | **986** (1,012 µs) | 1,030 (969 µs) | 1,038 (962 µs) | 15,328 (63.6 µs) | 1,431 (697 µs) |
| `transfer_txn` (2 upd + 1 ins) | **57.6k** (17.3 µs) | 50.7k (19.7 µs) | 862 (1,160 µs) | 141.5k (7.0 µs) | 229.2k (4.3 µs) |
| `join_audit_count` | **22.1k** (45.1 µs) | 45.5k (21.9 µs) | 1.2k (846.9 µs) | 87.4k (11.3 µs) | 120.3k (8.2 µs) |

---

## 2. File-Backed Engines (all on `jemalloc`)

> **Durability note:** Each engine uses its default file durability settings:
> - **TrixDB (`trixdb-file`):** `redb` with `RedbDurability::Immediate` (fsync per commit)
> - **Turso (`turso-file`):** native MVCC defaults
> - **GlueSQL (`gluesql-redb`):** `redb` default durability
> - **Stoolap (`stoolap-file`):** in-memory MVCC row store + columnar volumes with async/buffered WAL (not fsyncing per commit)
> - **SQLite (`sqlite-file`):** WAL mode, `PRAGMA synchronous = NORMAL`

| Workload | **TrixDB** (`redb` fsync) | **Turso** (default MVCC) | **GlueSQL** (`redb`) | **Stoolap** (in-mem + WAL) | **SQLite** (WAL `NORMAL`) |
|---|---:|---:|---:|---:|---:|
| `bulk_insert` | **25.7k** (3,897 µs) | 31.6k (3,169 µs) | 22.7k (4,401 µs) | 651.5k (153 µs) | 151.4k (84 µs) |
| `point_select` | **614.5k** (1.5 µs) | 112.1k (8.8 µs) | 546 (1,833 µs) | 2,367.0k (0.3 µs) | 660.9k (1.4 µs) |
| `range_scan_100` | **26.8k** (33.7 µs) | 25.6k (35.2 µs) | 246 (4,059 µs) | 62.5k (12.2 µs) | 52.7k (14.5 µs) |
| `index_branch_scan` | **21.5k** (30.9 µs) | 24.0k (28.8 µs) | 200 (4,960 µs) | 60.2k (3.8 µs) | 35.5k (14.0 µs) |
| `aggregate_group_by` | **933** (1,071 µs) | 1,000 (998 µs) | 167 (5,982 µs) | 18,717 (51.9 µs) | 1,417 (704 µs) |
| `transfer_txn` (2 upd + 1 ins) | **633** (1,581 µs) | 402 (2,489 µs) | 147 (6,822 µs) | 97,343 (10.2 µs) | 3,233 (153 µs) |
| `join_audit_count` | **17.6k** (56.6 µs) | 47.2k (21.1 µs) | 171 (5,833 µs) | 34.6k (28.8 µs) | 87.0k (11.4 µs) |

---

## 3. Allocator Impact on TrixDB (`trixdb-memory`, WSL2 Linux)

| Workload | glibc `malloc` | `mimalloc` | **`jemalloc`** | `jemalloc` vs glibc |
|---|---:|---:|---:|---:|
| `bulk_insert` | 123.9k | 153.9k | **174.5k** | **+41%** |
| `point_select` | 542.3k | 535.9k | **656.3k** | **+21%** |
| `range_scan_100` | 14.4k | 22.5k | **27.4k** | **+90%** |
| `index_branch_scan` | 18.4k | 23.4k | **28.9k** | **+57%** |
| `aggregate_group_by` | 687 | 772 | **986** | **+44%** |
| `transfer_txn` | 42.9k | 47.3k | **57.6k** | **+34%** |
| `join_audit_count` | 14.0k | 19.1k | **22.1k** | **+58%** |

---

## Key Takeaways

1. **vs. Turso (`0.8.4`):** TrixDB is **5.4x–5.5x faster on point lookups** (`1.4–1.5 µs` vs `8.1–8.8 µs`), **1.6x faster on durable file transactions** (`633` vs `402` ops/s), and roughly tied or ahead on range scans, index branch scans, and `GROUP BY`. Turso leads on `bulk_insert` (1.2x–1.6x) and `join_audit_count` (2.1x–2.7x).
2. **vs. GlueSQL (`0.21.0`):** On the same `redb` storage backend (`trixdb-file` vs `gluesql-redb`), TrixDB is **1,126x faster on `point_select`**, **109x faster on `range_scan`**, **107x faster on `index_branch_scan`**, **103x faster on joins**, and **4.3x faster on `transfer_txn`**.
3. **vs. Stoolap (`0.5.2`):** Stoolap is an in-memory-first MVCC engine with compressed columnar volumes, Rayon parallelism, and buffered WAL persistence rather than disk-backed B-tree pages + fsync per commit; it leads the pack on analytical and in-memory workloads, even beating C SQLite on point selects, range scans, and `GROUP BY`.
4. **vs. SQLite (C):** On file-backed `point_select`, TrixDB reaches **93% of C SQLite's speed** (`614.5k` vs `660.9k` ops/s, `1.5 µs` vs `1.4 µs`).
5. **Allocator:** Switching Linux deployments from glibc `malloc` to `jemalloc` improves TrixDB throughput by **+21% to +90%** across every in-memory workload.

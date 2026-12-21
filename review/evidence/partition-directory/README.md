# Partition directory probe

On Windows x64, use the release profile and a quiet host. The baseline is
commit 86f2c699 plus the probe in 385a9c9a. Run:

```sh
TRIXDB_CARGO_QUEUE=1 python -B review/roadmap/check.py root 1800 run --locked --release -p trixdb-sql --example partition_directory_probe
TRIXDB_CARGO_QUEUE=1 python -B review/roadmap/check.py root 1800 run --locked --release -p trixdb-sql --example partition_directory_probe -- --automatic
```

The static run uses 12, 365 and 1024 declared hourly partitions, 64 rows
distributed across the directory, a reused prepared count with narrow, empty
and broad bounds, and individual committed inserts into an existing bucket.
The automatic run creates the same number of hourly buckets with one row each.
Five rounds report nanoseconds per operation. Counts are checked against
independently computed expectations. Setup, bucket creation and cleanup are
outside the measured windows. The file backend uses its normal durable commit
settings. These are single-host observations, not a throughput guarantee.

## Covering unique indexes

Run `python -B review/roadmap/check.py root 1800 run --locked --release -p trixdb-sql --example partition_unique_probe` with
`TRIXDB_CARGO_QUEUE=1`. The before run used engine 9fc767a9 and the same
probe source. The after run uses the covering-key change. Both use fixed RANGE
COLUMNS, a separate primary key `(id, ts)` and unique secondary
`(tag, ts)`. Sixty-four seed rows are distributed across the directory.
Each of five rounds inserts ten new rows into an existing middle partition
and commits once. Reported time is elapsed per insert including its share of
the commit. Setup and partition creation are excluded.

The CSV files contain all rounds. Median microseconds per insert, before
and after, follow.

| Backend | 12 partitions | 365 partitions | 1024 partitions |
|---|---:|---:|---:|
| Memory | 20.5 → 18.2 | 114.8 → 15.2 | 233.7 → 22.9 |
| File | 1264 → 1171 | 1506 → 1087 | 1664 → 1187 |

The probe measures existing buckets on Windows x64 with normal file
durability. New bucket creation and workloads with global fallback indexes
can still incur directory-sized work.

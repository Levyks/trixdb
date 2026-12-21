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

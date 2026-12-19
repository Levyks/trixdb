# Measurement provenance

The engine and native bridge were built from TrixDB `ac243c39` with clean sibling `tnswire` `03e19f5568592bf326466c703bd290f4b7ef4cfe`. Subsequent commits add only the benchmark harness and evidence. Both native builds used Cargo release with `native-allocator` (mimalloc). The Windows JNI script linked the release static library with MSVC and reported LNK4098. Linux linked its release static library with GCC. Generated Java glue came from the same bridge source at `017193b8`, with identical `crates/trixdb-ffi/src` and Java native source at `ac243c39`. The only bridge change was `boltffi.toml`. ABI 2 and functional smoke checks passed on both hosts.

Windows used AMD Ryzen 7 8700F, 8 cores and 16 threads, 31.6 GiB visible RAM, Windows 11 build 26300, NTFS on C:, Rust 1.98.0, Temurin 21.0.11, .NET SDK 10.0.301 and runtime 10.0.9. The final managed binaries were rebuilt with SDK 10.0.301. An earlier run built using a preview SDK was excluded.

Linux used Docker Desktop on the same machine, Debian 12, WSL2 kernel 6.18.33.2, 16 virtual CPUs, 19.5 GiB visible RAM, Rust 1.100.1, Temurin 21.0.13.1, .NET SDK 10.0.405 and runtime 10.0.16. Database files lived in the container's writable Linux overlay filesystem, with no Windows filesystem bind mount. This is virtualized storage, and its flush behavior cannot establish physical-device latency. The pinned Dockerfile records the image inputs.

SQLite JDBC was Xerial 3.53.4.0 and Microsoft.Data.Sqlite 10.0.0 used SQLite 3.53.3. SQLite file mode verified WAL and synchronous FULL. TrixDB file mode used the facade's default immediate durability, explicitly requested in the JDBC URL. Every file run reopened and verified all 10,000 rows. Each operation checked counts and results against an independent model. Both bindings reused prepared commands. Each batch consists of 100 individually executed updates in one transaction.

Each host has 96 independent process trials, with three trials per binding, mode, workload and engine. Engines alternate order by trial. Runs were sequential across hosts after builds and smoke checks. Throughput is operations per second, where one batch is one operation. Percentiles describe per-operation elapsed time. The summary reports medians of the three per-process statistics. Setup, seeding, verification and process startup are excluded. CPU affinity and power settings were not changed. Background activity was not controlled beyond checking for builds and running the trials sequentially.

The largest ratio of slowest to fastest trial duration was 1.28 on Windows (Java, memory, update_commit, SQLite) and 1.89 on Linux (Java, file, batch100, TrixDB). The largest individual p99/p50 ratios were 20.79 on Windows (C#, file, batch100, TrixDB, trial 3) and 28.88 on Linux (Java, file, batch100, TrixDB, trial 2). All trials are retained in the JSONL files.

Native SHA-256 hashes

| Host | Artifact | SHA-256 |
|---|---|---|
| Windows | C# | `1dc40d505021a314e5d46d828c72976af0f32b3a8635e82af674e9c95aeda83b` |
| Windows | JNI | `2836dccff9c779dd7fa8a406d27bc885954a11f448528e001a36500094d75fcf` |
| Linux | C# | `868d4194d46c362a6a77b75b0f6976871b6c81636ed066e7107dba234f1272e0` |
| Linux | JNI | `32d3b0047287345a96d02c0a29d8babe89ed2b501c0b2388f8dc8db2799ffb34` |

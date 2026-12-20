# Architectural binding measurements

The final results are in [final-summary.md](final-summary.md). The raw process records are [Windows](final-windows.jsonl) and [Linux](final-linux.jsonl). The tables include same-mode comparisons and the requested TrixDB memory versus SQLite file comparison. [Longer repeats](followups-summary.md) cover memory writes, Java point reads and C# range reads. Their raw records are in [Windows](followups-windows) and [Linux](followups-linux).

## Builds and environment

The immediate baseline is `262e2dde`. The final native and managed sources are `25707e50`. Later changes to reporting and documentation do not affect those binaries. The clean sibling `tnswire` was pinned to `03e19f5568592bf326466c703bd290f4b7ef4cfe`. Native builds used the release profile and `native-allocator` with mimalloc. JNI linked the matching release static library. Windows MSVC reported LNK4098 while linking. Linux used GCC. Exact artifact hashes are in [Windows](final-windows-artifacts.json) and [Linux](final-linux-artifacts.json).

Windows ran on an AMD Ryzen 7 8700F with 8 cores, 16 logical processors and 31.6 GiB visible RAM. Windows 11 build 26300 used NTFS, Rust 1.98.0, Temurin 21.0.11 and .NET SDK 10.0.301 with runtime 10.0.9. Linux ran on the same machine in an owned Docker Desktop container with Debian 12, WSL2 kernel 6.18.33.2, 16 virtual CPUs, 19.5 GiB visible RAM, Rust 1.100.1, Temurin 21.0.13.1 and .NET SDK 10.0.405 with runtime 10.0.16. Its database files lived in the writable Linux overlay filesystem without a Windows bind mount. Virtualized flush behavior does not establish physical-device latency. The pinned image inputs are in [the Dockerfile](../Dockerfile).

SQLite JDBC was Xerial 3.53.4.0. Microsoft.Data.Sqlite 10.0.0 used SQLite 3.53.3. File SQLite used WAL and FULL synchronization. TrixDB file mode used immediate durability. Memory mode has no durable disk commit. A batch is 100 individual prepared updates followed by one commit. The workload does not use a bulk-update shortcut.

## Measurement

Each process seeded a fresh 10,000-row database and prepared its command once. Point reads select one value, range reads consume 100 rows, and update-commit performs one update and commit. The harness checks each result against an independent model, checks the final state and reopens file databases for verification. Seeding, process startup and verification are outside the timed region. Timing includes managed calls, materialization and commit acknowledgement. No Rust entry point was timed directly.

The main matrix has five fresh processes per version, binding, mode and workload. The runner rotates version order. Warmup/measured counts are 3,000/20,000 for point, 300/1,500 for range, 20/150 for update-commit and 10/50 for batch. Throughput is operations per second, with a batch counted as one operation. Percentiles are per-operation elapsed times. Summary cells report medians of process statistics and the range of process throughput. Ratios are medians of paired trial rates.

Cargo and rustc activity pauses the current matched block, which is retried after 20 seconds of observed quiet. Completed blocks are retained. The Linux controller checks Windows Cargo activity every five seconds and sets a marker inside the container. Short activity between checks can escape detection. Other host activity was not controlled, and no affinity or power settings were changed. [Host samples](final-host-load.jsonl) showed median system CPU utilization of 15.3% during the Windows matrix and 13.9% during Linux. The Windows matrix had no retried blocks and Linux had two. The widest throughput spread was 2.07× on Windows and 2.13× on Linux. The largest process p99/p50 ratios were 36.6× and 43.4× respectively. These are noisy host measurements.

Longer repeats use seven paired trials. Memory updates use 3,000/20,000 warmup/measured operations, memory batches use 100/500, Java point uses 10,000/100,000 and C# range uses 1,000/5,000. They help distinguish short-run JIT effects and noise from sustained changes. The [follow-up host samples](followups-host-load.jsonl) start partway through the Windows repeats.

Separate [Windows](final-alloc-windows.jsonl) and [Linux](final-alloc-linux.jsonl) diagnostics enable per-thread managed allocation counters. Divide `managed_alloc_bytes` by `iterations` for bytes per operation. These counters exclude native allocations and do not measure total memory. C# point rose from 1,480 to 1,616 B/op and range fell from 15,960 to 9,744 B/op on both hosts. Java range fell from approximately 15,900–16,800 to 8,024 B/op. The allocation runs do not support latency claims.

## Interpretation

The packed path reduces managed allocation substantially for ranges. Java range throughput improved in the main matrix on both hosts. C# range was mixed in the short Windows matrix, while the longer repeats favored the final build on both hosts. Point and write throughput remained close to baseline across the longer repeats, with wide trial ranges in some cells. SQLite was generally faster for range reads and in-memory writes. Durable file commits dominate file-write timing, especially in the virtualized Linux environment.

The earlier [five-version exploration](architecture-summary.md) includes an integer write specialization that was removed for lack of consistent benefit. Its `compat` uses original managed code with the new native library, `new` adds packed managed readers and `variant` adds the guarded write specialization. The native-only step includes shared read and storage changes. The [raw Windows](architecture-windows.jsonl) and [raw Linux](architecture-linux.jsonl) records and matching artifact hashes remain available. These results cannot isolate the undo and singleton-scan changes individually. The final ABI-3 build uses the generic storage changes and omits the guard.

The remaining costs include SQL execution, native row construction, managed materialization, individual update calls and durable commits. These experiments do not establish an absolute performance ceiling. A bulk API, relaxed durability or a different workload would change the comparison.

## Reproduction

Build matching baseline and final Java/C# bindings from the revisions above using [the build guide](../README.md). Use the repository Cargo queue wrapper, JDK 21, release native libraries with `native-allocator`, and the matching JNI static library. Build the C# applications in Release. On Linux, run the SDK from a directory without the nested Windows SDK pin when using the recorded 10.0.405 SDK. Configure `old`, `final` and `sqlite` executable arrays under both `java` and `csharp` in a local JSON file. The SQLite entry can use the final executable.

```sh
python -B bench/bindings/hash_artifacts.py CONFIG
python -B bench/bindings/check_mixed_abi.py CONFIG
python -B bench/bindings/run_comparison.py --config CONFIG --output NEW_JSONL --scratch LOCAL_DIRECTORY --versions old final sqlite --trials 5 --resume --pause-on-cargo
python -B bench/bindings/run_followups.py --config CONFIG --scratch LOCAL_DIRECTORY --output-dir FOLLOWUP_DIRECTORY --pause-on-cargo
python -B bench/bindings/summarize_comparison.py WINDOWS_JSONL LINUX_JSONL --trials 5 --new-version final
python -B bench/bindings/summarize_followups.py WINDOWS_FOLLOWUP_DIRECTORY LINUX_FOLLOWUP_DIRECTORY
```

For separate allocation diagnostics set `TRIXDB_BENCH_ALLOCATIONS=1` in the process environment and run `run_comparison.py` with one trial. Use fresh output paths and a local filesystem. In Docker Desktop, keep Linux scratch inside the container. Use `--pause-file` to gate the Linux runner from a host monitor when host builds can compete.

Windows serial workspace tests passed 1,964 tests in 106 result groups. Both hosts passed all three release FFI tests, JDBC suites, MySQL/Oracle ADO acceptance and the mixed-ABI rejection check. The C# packed golden and malformed cases run in ADO acceptance.

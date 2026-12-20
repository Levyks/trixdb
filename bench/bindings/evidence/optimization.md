# Binding optimization measurements

The [full summary](optimized-summary.md) reports all workloads, median process percentiles, throughput ranges, paired speedups and the requested TrixDB memory versus SQLite file comparison. The `optimized-*.jsonl` files contain all 144 process trials per host. Each workload checks its result against the independent model, and file runs reopen and verify the database. A batch is 100 individual updates in one transaction.

## Builds and environment

Original managed sources came from `039f31bd`, whose engine is `ac243c39`. Optimized native sources are `c7401aee` and optimized managed sources are the same checkout, with C# changes through `deb49d48`. Java production sources are unchanged. Both native variants used the same release profile and `native-allocator` feature, with mimalloc enabled. JNI linked the corresponding release static library. The sibling `tnswire` was clean at `03e19f5568592bf326466c703bd290f4b7ef4cfe`.

Windows used Rust 1.98.0, Temurin 21.0.11 and .NET SDK 10.0.301 with runtime 10.0.9. JNI was linked with JDK 21 headers and MSVC reported LNK4098. Linux used Rust 1.100.1, Temurin 21.0.13.1 and .NET SDK 10.0.405 with runtime 10.0.16. Linux ran in the owned Docker Desktop container on the same Ryzen 7 8700F host. Its database files were on the Linux overlay filesystem with no Windows bind mount. The virtualized filesystem does not establish physical disk latency. CPU affinity and power settings were unchanged. The host was busy and background activity was uncontrolled.

SQLite JDBC was Xerial 3.53.4.0. Microsoft.Data.Sqlite 10.0.0 used SQLite 3.53.3. SQLite file runs used WAL and FULL synchronization. TrixDB file runs used immediate durability. Three fresh-process trials rotate original, optimized and SQLite ordering. Setup and verification are outside the timed region. Percentiles are medians of process percentiles, and speedup is the median of paired throughput ratios. Each rate range spans the three process trials.

| Host | Artifact | SHA-256 |
|---|---|---|
| Windows | Original C# native | `1dc40d505021a314e5d46d828c72976af0f32b3a8635e82af674e9c95aeda83b` |
| Windows | Original JNI | `2836dccff9c779dd7fa8a406d27bc885954a11f448528e001a36500094d75fcf` |
| Windows | Optimized C# native | `402a30d0cddc4b34dc326600daa14191e7f6769429a7ba6fcb52317af58fc5ee` |
| Windows | Optimized JNI | `a05001bc607c9bd7e61750c4dd5ecbbb9e60369db756def8c575840e4545e91d` |
| Windows | Original managed C# | `99778af7ae68e4b994ba7555a557495e600a1c3540c52b1593b28cc6b6dad898` |
| Windows | Optimized managed C# | `83a0279b9c7583fed04fe193a2ff138c252936c89fb4e6625cceed7a8f4c6526` |
| Linux | Original C# native | `263c52cb45cad334d94aaffb7fc97665914c88e7b0e9b942207b50b60c985a26` |
| Linux | Original JNI | `e60e7263d76f967ec8a93c5688ab5f5a0df77e56d5991cd7946e829ff4fa35cd` |
| Linux | Optimized C# native | `46d2b24a59ae0332dd7b2125e490e6a0e7b6e87e0030ff91035315d6ca58fc7d` |
| Linux | Optimized JNI | `54e7572ac066d5b6c224b339ba4fd81e43c30f151da23dcf7540971161dd8e00` |
| Linux | Original managed C# | `52ae681a403b1d28cbdee68b98a1f74476c07761455b973e474e0d624a21ae95` |
| Linux | Optimized managed C# | `86cb5675d46c2300de662d89fa98892d8344ce93503548b88421fbd1c099e4e6` |

## Findings and limits

Explicitly typed projected binds caused C# to recompile on each execution. Session-local specializations now share the existing statement cache limits, including its 2 MiB byte budget and LRU eviction. The C# provider also reuses uncancelled cancellation tokens, avoids empty mutation cursor and receipt work, and reads signed integers directly when the column type permits. Point reads improved substantially on both hosts. Range reads also improved, with native row fetch and conversion remaining a substantial cost. SQLite remained faster for these read shapes.

Java point and update differences in the short matrix varied by host. Seven longer alternating trials, with 3,000 warmup and 20,000 measured memory operations, gave median paired optimized/original ratios of 1.001 and 0.978 on Windows, and 1.000 and 1.083 on Linux for point and update respectively. Raw trials are in `java-steady-*.jsonl`. These measurements do not establish a consistent Java speedup or regression.

File update latency is dominated by durable commit and varies considerably with host and filesystem. The memory/file ratios compare different durability guarantees. A single batch still requires 100 public update executions and one commit. The remaining cost includes binding calls, row processing and transaction work. Additional native fetch conversion and sequence-free update changes did not provide consistent cross-binding wins and were reverted. The `fetch-linux.jsonl` comparison uses the earlier typed cache implementation and its fetch visitor variant. The `write-*.jsonl` comparison uses that earlier typed cache and the reverted write candidate. Windows write diagnostics used JDK 25, so they are exploratory. Linux used JDK 21.

These results indicate a practical stopping point for the measured low-risk changes. They do not establish an absolute ceiling. A faster bulk API or relaxed synchronization would change the workload or durability contract. Neither was substituted in the main matrix.

## Verification

The Windows release workspace test passed 1,959 tests across 104 result groups with no failures. It ran through the Cargo queue wrapper with `--locked --release --workspace --features trixdb-sql/test-support`. The targeted cache tests covered type separation, stale schema, raw SQL reuse, eviction and oversized entries. The Java JDBC suites and the C# MySQL and Oracle acceptance programs passed on both hosts using the optimized native artifacts.

## Reproduction

Build the original and optimized native artifacts and C# providers from the revisions above, using the [binding build guide](../README.md). Install the Java JDBC artifacts and supply each matching JNI jar on the classpath. Set each C# application's native library beside its managed output. Configure the executable arrays under `java` and `csharp` with `old`, `new` and `sqlite` entries in a local JSON file. `sqlite` can use the `new` executable because the engine is selected by the harness argument.

Run `python -B bench/bindings/run_comparison.py --config CONFIG --output NEW_JSONL --scratch LOCAL_DIRECTORY` on each host. Run `python -B bench/bindings/summarize_comparison.py WINDOWS_JSONL LINUX_JSONL` to reproduce the summary. The Java follow-up uses `--versions old new --languages java --modes memory --workloads point update_commit --trials 7 --warmup 3000 --iterations 20000`. Use a fresh scratch directory on the relevant local filesystem.

# C# managed experiments

Three alternating Windows trials, fresh process and database per workload. The host was busy, so file-write tail measurements are noisy. Values below are medians of total time divided by operations in microseconds.

| Mode | Workload | Original | Typed native | Typed native and managed |
| --- | --- | ---: | ---: | ---: |
| Memory | Point | 26.78 | 4.51 | 3.47 |
| Memory | Range100 | 100.82 | 50.37 | 46.64 |
| Memory | Update commit | 9.35 | 9.46 | 9.22 |
| Memory | Batch100 | 689.24 | 690.43 | 631.47 |
| File | Point | 29.90 | 4.92 | 3.94 |
| File | Range100 | 115.88 | 58.28 | 53.01 |
| File | Update commit | 4595 | 4777 | 4799 |
| File | Batch100 | 8980 | 9490 | 9359 |

The native typed cache is from ec861667, with engine baseline ac243c39. Managed candidate a99f6be3 adds cancellation token reuse, scoped native leases and integer getters. The old and typed variants use the same baseline managed assembly. Raw observations are in csharp-managed-ab.jsonl.

SHA-256 native original 1dc40d505021a314e5d46d828c72976af0f32b3a8635e82af674e9c95aeda83b, typed 91844a49985daa9fea46a6851f389205d769a0ee596578342817ab2490d540cd. Managed original 83d9005f62c5cd0e876e36467563e0744db09a0e10e0ac6a5f88b9ef5ae2ec03, candidate 7f1ce82fc93cd61b216d353c989ce7da51673ab4a097b00d5c2d54ca12c74f66.

A separate experiment acquired a direct query cursor instead of an execution handle for statements described as queries. Three alternating trials with the typed native library showed memory point 3.67 to 3.93 µs, range 47.42 to 50.56 µs, and batch100 647 to 901 µs. File results were noisy. The change was rejected and removed. Raw observations are in csharp-direct-query-ab.jsonl.

Workloads and warmup counts follow the paired benchmark contract. The diagnostic profile measures public ADO.NET calls with additional instrumentation and is not a substitute for paired timings.

## Write path and fetch candidate

Three alternating trials compare managed a99f6be3 with typed native ec861667, the write-path candidate with the same native library, and the write candidate with fetch native 065bc59c. Raw observations are in csharp-write-fetch-ab.jsonl. Fetch DLL SHA-256 a380e9bef370dfa6ec034bee4b6356f61b97b1849ff6331a7177eb660e745f65.

The write candidate reuses the immutable identity key request, avoids materializing empty generated-key results, and only takes a cursor when the execution summary reports rows. The native execution contract gives mutation and command outcomes no cursor. Memory batch100 improved in all three paired trials, with medians 705 to 638 µs. Memory update medians were 9.37 to 9.04 µs. File writes were dominated by variable durable commit latency. Read differences across these processes were noisy.

# EF Core 10.0.4 specification qualification

The complete upstream suite has **not** passed or been fully wired. The inventory contains 319 exported test types and 8,996 distinct method definitions. The provider has 237 concrete fixtures covering 8,647 definitions. The remaining 349 definitions across 9 declaring types are listed in [UNCOVERED.md](UNCOVERED.md) and `uncovered-methods.json`. `unbound-types.json` lists 61 types without a derived fixture, including types whose inherited methods are covered elsewhere. Method definitions are not xUnit data rows.

The upstream source comparison used EF Core tag `v10.0.4`, commit `9dae88ee8afe88ac03286758b568d628fe05e5c6`. The two specification packages, and the test-only proxies package, are pinned to 10.0.4. The test SDK is 18.0.1, xUnit is 2.9.3, and its VSTest runner is 3.1.5. The test project targets .NET 10. Build and native SHA-256 values are recorded in `../TrixDB.EntityFrameworkCore.SpecificationTests/evidence/builds.json`.

## Executed results

The table counts unique VSTest test ID and display-name pairs per dialect. Repeated IDs with the same outcome are counted once. The query and tooling runs overlap by seven cases, and the query adapter reports six repeated IDs. All 13 repetitions per dialect are excluded. Historical model-builder results in the `extra` ledger are replaced by the corrected model ledger. Failures and upstream skips remain visible.

| Group | MySQL pass | MySQL fail | MySQL skip | Oracle pass | Oracle fail | Oracle skip |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Query and navigation | 12,048 | 2,596 | 63 | 12,083 | 2,567 | 63 |
| Additional query | 299 | 180 | 3 | 243 | 236 | 3 |
| JSON and tooling | 634 | 311 | 5 | 640 | 305 | 5 |
| Nonquery | 5,165 | 854 | 71 | 5,315 | 704 | 71 |
| Find | 363 | 48 | 0 | 411 | 0 | 0 |
| Model builder | 1,364 | 0 | 132 | 1,364 | 0 | 132 |
| Graph and field mapping | 6,652 | 1,164 | 0 | 6,800 | 1,016 | 0 |
| Proxy | 2,092 | 154 | 0 | 2,097 | 149 | 0 |
| Interception and other services | 721 | 32 | 0 | 721 | 32 | 0 |
| Northwind bulk update | 98 | 74 | 3 | 100 | 72 | 3 |
| Additional model and interception | 195 | 40 | 0 | 171 | 64 | 0 |
| Additional associations | 289 | 20 | 4 | 280 | 29 | 4 |
| Provider compliance | 19 | 2 | 0 | 19 | 2 | 0 |
| Mapping and EF property include | 230 | 12 | 0 | 234 | 8 | 0 |
| Malformed JSON | 18 | 8 | 0 | 18 | 8 | 0 |
| Relational associations and operators | 54 | 42 | 0 | 69 | 27 | 0 |
| Compiled model | 10 | 4 | 0 | 10 | 4 | 0 |
| Relational logging | 1 | 12 | 0 | 1 | 12 | 0 |
| **Total** | **30,252** | **5,553** | **281** | **30,576** | **5,235** | **281** |

Three MySQL query methods timed out after method-level retries. Their fully qualified names are in `query-MySql.jsonl.gz.summary.json`. `Delete_with_cross_apply` and `Delete_with_outer_apply` in the Northwind bulk suite timed out in both dialects after 60-second runs and 120-second retries. These methods have no recorded outcomes. The ledgers contain skipped IDs, failure messages and abbreviated stacks where available. Full TRX files are needed for complete diagnostics.

The additional `more-*` ledgers record their exact build hashes in their summaries. These runs include provider logging and compiled-model failures without adjusting upstream assertions. The query shards used `spec-json-bin`, proxy used `spec-proxy-fixed-bin`, JSON and tooling used `spec-clean-bin`, and the clean nonquery, Find, additional query and service runs used `spec-all-bin`. The graph and field results come from the historical `extra` ledgers, excluding model-builder cases. Model-builder results use the corrected logging helper. Earlier nonquery and extra ledgers are retained as historical evidence and are not added to the totals. The native DLL hash is recorded in `builds.json` and the Northwind run records its own test assembly hash.

`python summarize-evidence.py` from the specification test directory reproduces these counts. The inventory README describes building and running shards. The `qualify-nonquery.py` and `qualify-northwind.py` runners cover the nonquery and time-limited bulk groups. `collect-shards.py` retains individual results and reports missing method runs. The native library must match the engine ABI and be copied beside the test assembly.

## Remaining limitations

Unwired families include database functions, spatial mapping, stored-procedure queries and updates, migration and update SQL generator baselines, and additional query, fixture and tooling groups. See the per-type reasons in `UNCOVERED.md`. Wired tests still expose translation, JSON, generated-value, transaction, connection-event, type conversion and concurrency failures. The precompiled-query tests also report unsupported runtime-key generation. A failed, skipped, timed-out or unwired case is never treated as a pass.

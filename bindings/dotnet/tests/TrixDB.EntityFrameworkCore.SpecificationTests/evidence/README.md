# EF Core specification evidence

These are per-case VSTest results for Microsoft EF Core 10.0.4 specification bases.
Each gzip file contains UTF-8 JSON lines with the test ID, display name, class,
outcome, and up to 1,000 characters of the failure message and five stack lines.
The unabridged TRX remains necessary for complete diagnostics and captured output.
Skipped cases are upstream `NotExecuted` outcomes and are never counted as passes.

The native Windows x64 debug library used for these runs had SHA-256
`F2CF4C9748B1E89AF50244916316BB3A8F39A893507F6134B37A1657E7EDD431`.
The provider source was at `1c42a08f` plus the test fixtures subsequently
committed here. The runs used .NET 10 and the two explicitly selected dialects.

| Run | Dialect | Passed | Failed | Not executed |
| --- | --- | ---: | ---: | ---: |
| nonquery | MySql | 5,127 | 892 | 71 |
| nonquery | Oracle | 5,274 | 745 | 71 |
| extra | MySql | 8,012 | 1,168 | 132 |
| extra | Oracle | 8,160 | 1,020 | 132 |
| model rerun | MySql | 1,364 | 0 | 132 |
| model rerun | Oracle | 1,364 | 0 | 132 |

The first nonquery run excluded the subsequently added Northwind bulk fixture.
Its separate full run was interrupted after more than five minutes per dialect
and has no complete result ledger. Native execution rejects several UPDATE
forms, including `Update_Where_OrderBy_Skip_set_constant` and set operations.
Shard Northwind by method when investigating.

The extra run included the generic and non-generic model builder suites, four
graph tracking strategies and four field access modes. Its four model builder
failures were caused by the test helper using the wrong logging definitions.
The model rerun records the corrected helper. The graph and field failures
remain failures. The graph failures include numeric reads of Boolean values,
concurrency failures and notification collection requirements. Enforced property
access also encounters types without accessible properties.

Run `python qualify-nonquery.py --extra --native-path <absolute-library-path>
--results <owned-output-directory>` from the parent test directory for the
extra fixtures. Omit `--extra` for nonquery. The runner creates a new result
directory and exits nonzero for failures. Use `summarize-trx.py` to produce
another compact ledger from a TRX.

## Northwind bulk updates

The method-sharded run used the frozen test assembly with SHA-256
`96b69fe52b1f1c4305758fa44858118b30e6958fbca0a5f6cc88a80ea43eab9c`
and the native library hash recorded above. Each method ran in a separate
process with its own in-memory store. The runner discovered 91 methods.

| Dialect | Passed | Failed | Not executed | Timed-out methods |
| --- | ---: | ---: | ---: | ---: |
| MySql | 98 | 74 | 3 | 2 |
| Oracle | 100 | 72 | 3 | 2 |

Both `Delete_with_cross_apply` and `Delete_with_outer_apply` exceeded the
60-second method limit in both dialects. Each was retried separately with a
120-second limit and timed out again. No test outcomes were recorded for those
methods. The completed cases include unsupported UPDATE forms, translation
failures, and affected-row count mismatches.

`northwind-update.jsonl.gz` contains one record per method and dialect, with
case IDs, outcomes and abbreviated failure messages. The retry ledger records
the four additional timeouts. Full TRX and process logs should be retained in
the runner output directory when investigating failures.

Run `python qualify-northwind.py --test-assembly <absolute-test-dll>
--output <owned-output-directory> --timeout 60 --workers 3`. The runner
expects the matching native library beside the test DLL. Repeat `--method`
to restrict methods and `--dialect` to restrict dialects. Use
`summarize-northwind.py <summary.json> <new-ledger.jsonl.gz>` to compress
the resulting summary.

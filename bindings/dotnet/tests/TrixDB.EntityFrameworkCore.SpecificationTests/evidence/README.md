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

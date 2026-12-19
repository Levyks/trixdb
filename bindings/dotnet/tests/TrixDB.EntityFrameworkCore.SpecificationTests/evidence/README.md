# EF Core specification evidence

See [qualification and limitations](../../TrixDB.EntityFrameworkCore.SpecInventory/QUALIFICATION.md)
for the selected, deduplicated results. Run `python summarize-evidence.py` from
the parent directory to reproduce the totals.

Each gzip JSONL ledger contains VSTest IDs, display names, outcomes and
abbreviated failure diagnostics. Shard ledgers also identify the source shard.
The adjacent summary files record native and test assembly hashes and missing
methods. `builds.json` records the qualification builds.

The `extra` and `nonquery` ledgers retain earlier runs for provenance.
The selected totals use the corrected `model` and `nonquery-clean` ledgers.
The graph and field rows from `extra` remain selected. The Northwind bulk
ledger has a different format with one record per method and dialect.
Its retry ledger preserves timeouts. Full TRX files are needed for complete
diagnostics.

The `more-*` ledgers cover additional model, interception, association,
compliance, mapping, malformed JSON, relational, compiled-model and logging
fixtures. Each was run for both dialects against the same native DLL.

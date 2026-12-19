# EF Core specification qualification

The harness references Microsoft's EF Core 10.0.4 specification packages. Tests inherit the upstream assertions. The MySQL and Oracle runs use separate owned in-memory databases and a fresh TrixDB native library. Set `TrixDbNativePath` to the absolute path of the matching native library when building.

From `bindings/dotnet`, the following PowerShell commands build the harness and inventory, then run each discovered specification class in a separate process. Choose an owned output directory for the reports.

```powershell
$native = 'C:/path/to/trixdb_ffi.dll'
$output = 'C:/path/to/owned/spec-results'
dotnet build tests/TrixDB.EntityFrameworkCore.SpecInventory "-p:TrixDbNativePath=$native"
dotnet run --project tests/TrixDB.EntityFrameworkCore.SpecInventory --no-build -- "$output/inventory.json"
python tests/TrixDB.EntityFrameworkCore.SpecInventory/run-shards.py --inventory "$output/inventory.json" --output "$output/shards" --dialect MySql --timeout 240
python tests/TrixDB.EntityFrameworkCore.SpecInventory/run-shards.py --inventory "$output/inventory.json" --output "$output/shards" --dialect Oracle --timeout 240
```

Each shard writes a log, TRX and JSON summary. `--resume` reuses completed shards, including failed tests. Use `--only` to rerun a specific class with a longer timeout. A timeout or missing TRX is incomplete. Results include upstream skips as `NotExecuted`, never as passes. `--test-assembly` runs an explicitly built assembly with VSTest. An unrestricted run can take substantial time.

The inventory includes all exported classes in both specification assemblies with inherited test methods. `uniqueUpstreamTestMethods` counts method definitions, not data rows. `coveredUniqueTestMethods` counts definitions inherited by at least one concrete provider class. An inherited method can appear in multiple suites and an upstream override can change its behavior. These counts do not replace VSTest discovery or TRX outcomes. `uncoveredMethods` identifies unwired definitions. `compare-source.py <upstream-checkout> <inventory.json>` checks reflected type names against the pinned upstream source tree. The source checkout should be EF Core tag `v10.0.4`, commit `9dae88ee8afe88ac03286758b568d628fe05e5c6`.

Query generation scripts use SQLite's fixture declarations only as a coverage map. Provider-specific SQL baselines are not copied. Some suites need native features, fixture setup or tooling that are still unwired. See `UNCOVERED.md` and the per-shard results before interpreting the qualification.

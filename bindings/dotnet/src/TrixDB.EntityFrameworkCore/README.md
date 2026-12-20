# TrixDB for EF Core 10

Requires .NET 10 and the TrixDB native library for the host RID. Use the matching
TrixDB ADO.NET package and keep a data source alive for the lifetime of a named
memory database.

```csharp
using Microsoft.EntityFrameworkCore;
using TrixDB;
using TrixDB.EntityFrameworkCore;

using var source = TrixDbDataSource.Create("Data Source=orders;Mode=Memory;Dialect=MySql");
var options = new DbContextOptionsBuilder<OrdersContext>()
    .UseTrixDB(source, TrixDbDialect.MySql).Options;
using var db = new OrdersContext(options);
// OrdersContext derives from DbContext and accepts DbContextOptions<OrdersContext>.
db.Database.EnsureCreated();
var orders = db.Set<Order>().Where(o => o.Id > 0).ToList();
```

Use `TrixDbDialect.Oracle` with an Oracle data source for the Oracle dialect.
A connection string overload is also available for file-backed contexts and
tooling. The context owns its source in that case. For shared memory contexts,
pass the same data source explicitly.

## Local packages

From bindings/dotnet, run
`python -B scripts/pack.py --native-root <native-directory> --output <local-feed>`.
The native directory must contain ABI-3 release libraries for win-x86,
win-x64, linux-x64 and linux-arm64 in RID subdirectories. The script validates
binary architecture and verifies the packed assets and metadata. Build native
libraries separately using the repository Cargo queue. Both packages use
version 0.1.0.
Add that feed to the consuming project and reference
`TrixDB.EntityFrameworkCore` version 0.1.0. For CLI tooling also reference
`Microsoft.EntityFrameworkCore.Design` 10.0.4 with PrivateAssets=all and use
dotnet-ef 10.0.4. The ADO package carries the native asset for the packaged RID.

## Coverage

| Feature | Status |
| --- | --- |
| CRUD, tracking, generated single keys, concurrency | Tested in both dialects |
| Includes, pagination, repeated and nullable binds | Tested in both dialects with the quoted derived-table alias fix |
| Migrations, scripts, rollback, concurrent migration exclusion | Tested with disposable databases; DDL commits independently |
| CLI migration creation, application, script and scaffolding | Tested on Windows with disposable files |
| Composite catalog keys, foreign keys, indexes | Tested in both dialects |
| Computed value refresh, multiple generated columns, sequence key retrieval | Unsupported or unverified |
| Idempotent migration scripts | Unsupported |
| Microsoft relational specification suite, compiled queries, split queries, bulk operations | Unverified |
| Linux package and tooling qualification | Unverified |

DDL may commit before a later migration operation fails. Inspect the schema
and repair partial changes before retrying. Migration exclusion covers EF
clients sharing the same native database owner. Other SQL clients must
coordinate schema changes separately.

## Checks

From bindings/dotnet, with the native library available to the process:

```sh
dotnet run --project tests/TrixDB.EntityFrameworkCore.Tests
dotnet run --project tests/TrixDB.EntityFrameworkCore.Tests -- --migrations
dotnet run --project tests/TrixDB.EntityFrameworkCore.Tests -- --metadata
dotnet run --project tests/TrixDB.EntityFrameworkCore.Tests -- --offline
dotnet run --project tests/TrixDB.EntityFrameworkCore.Tests -- --derived
python -B tests/TrixDB.EntityFrameworkCore.Tooling/qualify.py
python -B tests/TrixDB.EntityFrameworkCore.Tooling/qualify_package.py --packages <local-feed> --run-rid win-x64
```

The tooling check uses dotnet-ef from PATH or the executable in
`TRIXDB_DOTNET_EF`. It creates and removes its own temporary projects and
databases. The derived-query check exercises paginated includes explicitly.

The package check uses an isolated NuGet cache and maps TrixDB packages to its local feed.
It publishes both consumers for all four RIDs and checks native selection.
Run on each matching host to verify execution. For a separate x86 .NET runtime,
pass its `dotnet` executable with `--dotnet` and use `--run-rid win-x86`.

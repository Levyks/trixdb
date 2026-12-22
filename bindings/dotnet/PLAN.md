# .NET provider plan

## Scope and versions

Deliver an embedded TrixDB ADO.NET provider and a first-party EF Core relational provider. Applications call the synchronous Rust engine through the existing FFI. No listener, Oracle client or SQL translation is required. Start with .NET 10 LTS and EF Core 10 as the proposed baseline. The local host has SDK 10.0.301 and .NET 10 runtime; its default SDK is a preview, so pin the stable SDK in the .NET build. Revisit the baseline when implementation starts. EF providers usually require matching major versions. Maintain separately tested EF major lines and pin compatible patch dependencies.

## Native boundary

The existing `crates/trixdb-ffi` exports database, session, prepared statement, execution, cursor, cancellation and template handles through BoltFFI 0.33.1. Reuse these exports and the structured value and error types. The installed 0.33.1 CLI lists C# generation. Its ability to generate the complete current interface, handle ownership and bounded fetch efficiently is unverified.

First run generation with skipped declarations forbidden into a disposable directory. Inspect generated signatures, native exports, errors, disposal, callbacks and runtime dependencies. Prove a typed parameter, cursor batch, cancellation and teardown on Windows and Linux. Prefer generated bindings. If a demonstrated gap remains, record it and use a narrow C ABI shim with source-generated P/Invoke and SafeHandle for the missing operation. Do not expose Rust layouts, allocators or unwinding to managed callers. Allocate and free buffers on the same side, validate lengths and versions, and keep handles alive across calls. Check ABI version at load and fail clearly on mismatches.

Keep engine borrows inside Rust calls. Explicit disposal closes children and rolls back unfinished work; finalization is a fallback. Define parent disposal with live children, concurrent disposal and stale handle errors. Preserve structured error code, phase, retry classification and message in a DbException subtype. Never report an uncertain commit as successful.

## ADO.NET surface

Provide `TrixDbProviderFactory`, `TrixDbDataSource`, `TrixDbConnection`, `TrixDbCommand`, `TrixDbParameter`, `TrixDbDataReader` and `TrixDbTransaction`. Register the factory through the normal .NET mechanism and support direct construction. Use a connection-string builder for file or named-memory identity, dialect and supported options. Define canonical path and option conflict handling. Keep a database owner alive for the named-memory scope even when no sessions are open. Each connection leases a separate session; both dialects can share one database. Avoid opening the same file independently within a process.

Use native SQL and parameter binding. Define named and positional placeholder handling from prepared parameter descriptors; reject missing, duplicate and unsupported directions explicitly. Start with input parameters and implement output/return parameters only where engine contracts support them. Preserve SQL null versus empty strings under dialect rules. Map DbType and provider types to FFI values without loss for decimals, unsigned integers, bytes, timestamps, offsets, intervals, UUID and JSON. Define explicit overflow and unsupported conversions. Return DBNull for SQL NULL. Document CLR representation for values beyond System.Decimal.

Prepare and reuse engine statements with changed parameters. Readers consume bounded row/byte batches, expose ordinal/name lookup, typed getters, schema tables and column metadata, and release cursors on exhaustion or early close. Handle affected counts and generated keys from engine receipts. Implement GetBytes/GetChars and streams with explicit lifetime and limits; test large values without per-cell native calls. Reject unsupported multiple results and behavior flags explicitly.

Connection open/close, begin/commit/rollback, savepoints and isolation must reflect actual engine state. Define autocommit transitions and DDL implicit commits for each dialect. Invalidate transactions after completion. Dispose rolls back pending work. Pooling, if enabled, returns only successfully reset sessions; discard on reset failure, cancellation uncertainty or unknown transaction state. Test schema, read-only and session settings after reuse. Do not promise unsupported isolation levels.

Expose synchronous execution first. Async APIs must document the synchronous engine limitation and avoid blocking caller threads for lengthy operations where feasible. Use per-execution cancellation tokens and bounded scheduling if needed; cancellation must reach the active native call without waiting for the session lock. Timeouts use the same mechanism and preserve the distinction between timeout, cancellation and engine errors. Test races, blocked execution and reuse after cancellation. Advertise only verified capabilities.

## EF Core relational provider

Ship a separate `TrixDB.EntityFrameworkCore` package with `UseTrixDB` configuration and provider services. Keep EF dependencies out of the ADO.NET package. Select dialect explicitly and carry it through model/query caches and SQL generation. Implement relational type mappings, SQL expression translation and generation for both dialects, quoting, parameters, null semantics, pagination, functions and generated values. Reject untranslatable predicates rather than silently evaluating them locally. Support materialization, tracking, relationships, includes and split queries, compiled queries and raw SQL with bound parameters.

Implement modification commands, identity/sequence retrieval, computed columns, concurrency tokens, affected-row checks and batching with correct ordering. Establish transaction and savepoint behavior and retry only when the engine guarantees safety. Do not retry ambiguous commits. Validate generated SQL against actual engine capabilities, including Oracle and MySQL differences.

Implement model conventions, model differ, migration SQL generation and history repository. Prove safe migration exclusion and dialect-specific DDL transaction behavior before claiming concurrent migration support. Support migration creation, application, scripts, repeatable deployment checks and rollback where supported. Implement design-time services and reverse engineering from real catalog metadata for `dotnet ef` scaffolding. Keep design-time dependencies separate. Test tooling discovery, snapshots, generated code and round trips. Unsupported operations must fail with useful diagnostics.

EF translation coverage is substantial work. Check the engine's SQL and metadata gaps with representative generated queries before estimating full coverage. Track each unsupported EF feature explicitly. Maintain EF major-specific adapters where APIs change. Dapper should work through standard ADO.NET; qualify mapping and parameter behavior with real Dapper tests.

## Distribution and acceptance

Package managed assemblies and native assets by RID in NuGet. Start qualification with win-x64 and linux-x64; add other RIDs only after native builds and clean-host tests pass. Avoid Java JNI linkage in the .NET loading path. Check native ABI compatibility, transitive libraries, package restore, publish and single-file behavior. Keep native version and managed package versions coordinated. No publishing without authorization.

1. Prove C# binding generation and ownership, or document the smallest fallback. Test missing and mismatched libraries.
2. Run ADO.NET tests for both dialects with memory and file storage. Cover two sessions, CRUD, typed binds, prepared reuse, metadata, transaction visibility, rollback, failure recovery and reopen. Include disposal, cancellation, pooling/reset, large values and template forks.
3. Run Dapper queries and writes, then EF CRUD, relationships, concurrency, generated keys and migrations. Exercise CLI scaffolding and migration scripts on clean databases.
4. Adopt Microsoft relational specification tests by feature. Record failures and unsupported cases with owners. Compare equivalent operations with direct Rust and JDBC, including errors and stored state. Assert independent expectations as well as parity. Use disposable fixtures and test both profiles.
5. Qualify packed NuGet artifacts on clean Windows and Linux hosts, including EF tooling, application publish and resource churn. Measure native crossings and bounded fetch costs. Mark each untested RID or feature unqualified.

Microsoft guidance

- [Writing a database provider](https://learn.microsoft.com/en-us/ef/core/providers/writing-a-provider) describes relational specification tests.
- [Provider versions](https://learn.microsoft.com/en-us/ef/core/providers/) explains major-version compatibility.
- [Design-time services](https://learn.microsoft.com/en-us/ef/core/miscellaneous/cli/services) covers scaffolding and tooling separation.
- [Client evaluation](https://learn.microsoft.com/en-us/ef/core/querying/client-eval) describes translation failure behavior.
- [Testing strategy](https://learn.microsoft.com/en-us/ef/core/testing/choosing-a-testing-strategy) recommends testing against the actual database.

## Proposed usage

The API names and connection-string syntax below are proposed and subject to the initial contract tests.

```csharp
using var dataSource = TrixDbDataSource.Create(
    "Data Source=orders;Mode=Memory;Dialect=MySql");
using var connection = dataSource.OpenConnection();
using var transaction = connection.BeginTransaction();
using var command = connection.CreateCommand();
command.Transaction = transaction;
command.CommandText = "INSERT INTO orders (id, name) VALUES (@id, @name)";
command.Parameters.Add(new TrixDbParameter("@id", 1));
command.Parameters.Add(new TrixDbParameter("@name", "sample"));
command.ExecuteNonQuery();
transaction.Commit();
```

The example assumes the table exists. Verify placeholder syntax against the native dialect before fixing the public contract. Bind directly to engine parameters rather than rewriting SQL.

```csharp
var options = new DbContextOptionsBuilder<OrdersContext>()
    .UseTrixDB(dataSource)
    .Options;
using var db = new OrdersContext(options);
var orders = await db.Orders.Where(o => o.Id > 0).ToListAsync();
```

## Feature matrix and risks

| Area | Acceptance |
| --- | --- |
| SQL and model caches | One relational provider with separate dialect service sets. Include dialect and relevant options in model and query cache identities. Verify simultaneous opposite profiles. No cross-dialect SQL rewriting. |
| Migrations | Generate dialect-specific operations and SQL, model snapshots and history records. Configure history location per database and prove migration exclusion and partial-DDL recovery. Fail unsupported operations explicitly. |
| Query translation | Test filters, projections, joins, grouping, pagination, nulls, functions, includes, split queries and parameterized compiled queries. Inspect generated SQL and results for each dialect. |
| Updates | Verify generated and computed keys, concurrency conflicts, affected counts, batches, rollback and savepoints. Define ordering and partial failures. |
| Tooling | Run dotnet ef migrations add, script, database update and dbcontext scaffold against disposable stores. Round-trip schema and generated code. |
| Optional features | Track ambient/distributed transactions, NativeAOT, trimming, spatial types and provider extensions individually. Reject unsupported features explicitly and publish qualification status. |

Full support requires an explicit feature matrix with pass, failure, unsupported and untested entries. Microsoft’s relational specification suite is extensive and version-specific. Adopt it incrementally, then run application tests and direct engine comparisons. An EF smoke test alone does not establish provider completeness. NativeAOT and ambient transaction support require separate feasibility and acceptance work.

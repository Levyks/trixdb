# Interception and loading specifications

Microsoft EF Core 10.0.4 specification bases, .NET 10, Windows x64.
Native debug DLL SHA-256
`F2CF4C9748B1E89AF50244916316BB3A8F39A893507F6134B37A1657E7EDD431`.
The final runs used the integrated specification harness with nonshared store cleanup.
The two ledgers contain VSTest outcomes and failure diagnostics for every
executed case. No cases were skipped.

| Suite | Pass | Fail |
| --- | ---: | ---: |
| Command interception, with and without diagnostics | 244 | 0 |
| Connection interception, with and without diagnostics | 16 | 20 |
| Transaction interception, with and without diagnostics | 68 | 4 |
| Materialization interception | 24 | 4 |
| Many-to-many load | 358 | 0 |
| Two databases | 1 | 3 |
| Service registration | 2 | 1 |
| Seeding | 4 | 0 |
| Logging | 4 | 0 |
| Each dialect | 721 | 32 |

Connection interception failures include connection string event values and
validation occurring during connection creation. Transaction failures request
unsupported isolation levels. Materialization failures involve JSON translation.
Two-database failures include connection string changes and lookup of the
backing table. Service registration fails the repeated-add collection check.
The command fixture supplies native identifier delimiters through EF's standard
RelationalTestStore hook. Each store uses real process-owned memory databases.

From bindings/dotnet, set TRIXDB_SPEC_DIALECT to MySql or Oracle and run

```powershell
dotnet test tests/TrixDB.EntityFrameworkCore.SpecificationTests -p:NuGetAudit=false -p:TrixDbNativePath=<absolute-dll-path> --filter 'FullyQualifiedName~InterceptionTrixTest|FullyQualifiedName~InterceptionWithDiagnosticsTrixTest|FullyQualifiedName~ManyToManyLoadTrixTest|FullyQualifiedName~TwoDatabasesTrixTest|FullyQualifiedName~TrixServiceCollectionExtensionsTest|FullyQualifiedName~SeedingTrixTest|FullyQualifiedName~LoggingTrixTest' --logger 'trx;LogFileName=results.trx'
```

Use summarize-trx.py to generate a ledger from each TRX. Relational logging
requires a provider-specific relational options builder, which the provider
does not expose. The base logging specification is exercised here.

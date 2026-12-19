# Unwired EF Core 10.0.4 specification methods

349 distinct method definitions lack a concrete provider binding. These are not test-case counts. Inherited methods may occur in several suites. The reasons below describe the missing harness or capability, not an upstream exemption.

| Declaring type | Methods | Missing coverage |
|---|---:|---|
| ``Microsoft.EntityFrameworkCore.Migrations.MigrationsInfrastructureTestBase`1`` | 25 | Four abstract historical-model diff tests require the EF 2.1/2.2/3.0 Identity snapshots and provider-specific snapshot models. The fixture also requires ExecuteSqlAsync. The SQLite reference supplies its own snapshots and SQL script assertions. |
| ``Microsoft.EntityFrameworkCore.Migrations.MigrationsSqlGeneratorTestBase`` | 49 | The upstream base explicitly requires overriding every virtual SQL test and supplying a geometry collection store type. No independently verified TrixDB SQL baselines exist for those operations. |
| ``Microsoft.EntityFrameworkCore.Query.FromSqlSprocQueryTestBase`1`` | 24 | Requires concrete stored-procedure names, arguments and seeded Northwind procedures. The TrixDB provider has no stored-procedure mapping or verified procedure fixture. |
| ``Microsoft.EntityFrameworkCore.Query.SpatialQueryTestBase`1`` | 84 | Requires spatial model mappings and geometry operations for NetTopologySuite types. The TrixDB EF provider does not register spatial type mappings. |
| ``Microsoft.EntityFrameworkCore.Query.SqlExecutorTestBase`1`` | 14 | Requires provider procedure SQL names and a DbParameter factory for the Northwind procedure scenarios. No verified TrixDB procedure fixture exists. |
| ``Microsoft.EntityFrameworkCore.Query.UdfDbFunctionTestBase`1`` | 106 | Requires the fixture to create and map database functions used by the test model, including scalar and table-valued functions. No TrixDB function DDL and execution fixture has been established; the SQLite compliance suite also excludes this base. |
| ``Microsoft.EntityFrameworkCore.SpatialTestBase`1`` | 5 | Requires NetTopologySuite geometry mappings and change-tracking comparers. The TrixDB EF provider does not register these mappings. |
| ``Microsoft.EntityFrameworkCore.Update.StoredProcedureUpdateTestBase`` | 28 | All 28 tests are abstract and require provider-specific procedure creation SQL and concurrency-token configuration. The TrixDB update provider has no stored-procedure command mapping. |
| ``Microsoft.EntityFrameworkCore.Update.UpdateSqlGeneratorTestBase`` | 14 | The base requires provider-specific SQL verification methods, a SQL generator and a rows-affected contract. Independently verified TrixDB SQL expectations have not been established for these cases. |

The inventory command in README.md lists the individual method names. `uncovered-methods.json` records the names for this snapshot. These methods have not been executed through a bound fixture and cannot count as passes.

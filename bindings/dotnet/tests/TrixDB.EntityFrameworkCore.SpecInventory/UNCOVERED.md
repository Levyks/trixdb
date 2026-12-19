# Unwired EF Core 10.0.4 specification methods

930 distinct method definitions lack a concrete provider binding. These are not test-case counts. Inherited methods may occur in several suites. The reasons below describe the missing harness or capability, not an upstream exemption.

| Declaring type | Methods | Missing coverage |
|---|---:|---|
| `Microsoft.EntityFrameworkCore.AdHocMiscellaneousQueryTestBase` | 39 | No dedicated ad hoc fixture or its per-test store setup. |
| `Microsoft.EntityFrameworkCore.ApiConsistencyTestBase`1` | 19 | No provider-specific API consistency fixture and assembly selection. |
| `Microsoft.EntityFrameworkCore.BadDataJsonDeserializationTestBase` | 5 | No malformed JSON deserialization fixture. |
| `Microsoft.EntityFrameworkCore.CommandInterceptionTestBase` | 35 | No command interception fixture and event assertions. |
| `Microsoft.EntityFrameworkCore.ComplianceTestBase` | 1 | No provider compliance fixture and declared exemptions. |
| `Microsoft.EntityFrameworkCore.ConferencePlannerTestBase`1` | 22 | No ConferencePlanner store fixture. |
| `Microsoft.EntityFrameworkCore.ConnectionInterceptionTestBase` | 9 | No connection interception fixture and event assertions. |
| `Microsoft.EntityFrameworkCore.DataBindingTestBase`1` | 38 | No data-binding fixture for the provider. |
| `Microsoft.EntityFrameworkCore.EntityFrameworkServiceCollectionExtensionsTestBase` | 3 | No service registration test fixture. |
| `Microsoft.EntityFrameworkCore.LazyLoadProxyTestBase`1` | 75 | No proxy-enabled fixture or proxy integration. |
| `Microsoft.EntityFrameworkCore.LoggingRelationalTestBase`2` | 9 | No logging fixture with expected event baselines. |
| `Microsoft.EntityFrameworkCore.LoggingTestBase` | 4 | No logging fixture with expected event baselines. |
| `Microsoft.EntityFrameworkCore.ManyToManyFieldsLoadTestBase`1` | 23 | No many-to-many loading fixture and seed data. |
| `Microsoft.EntityFrameworkCore.ManyToManyLoadTestBase`1` | 48 | No many-to-many loading fixture and seed data. |
| `Microsoft.EntityFrameworkCore.MaterializationInterceptionTestBase`1` | 7 | No materialization interception fixture. |
| `Microsoft.EntityFrameworkCore.Migrations.MigrationsInfrastructureTestBase`1` | 25 | No dedicated migrations infrastructure fixture. |
| `Microsoft.EntityFrameworkCore.Migrations.MigrationsSqlGeneratorTestBase` | 49 | No SQL generator test fixture with dialect-specific expectations. |
| `Microsoft.EntityFrameworkCore.MonsterFixupTestBase`1` | 12 | No MonsterFixup store fixture. |
| `Microsoft.EntityFrameworkCore.MusicStoreTestBase`1` | 16 | No MusicStore store fixture. |
| `Microsoft.EntityFrameworkCore.OverzealousInitializationTestBase`1` | 1 | No initialization regression fixture. |
| `Microsoft.EntityFrameworkCore.ProxyGraphUpdatesTestBase`1` | 85 | No proxy-enabled graph update fixture. |
| `Microsoft.EntityFrameworkCore.Query.AdHocMiscellaneousQueryRelationalTestBase` | 7 | No dedicated ad hoc fixture or its per-test store setup. |
| `Microsoft.EntityFrameworkCore.Query.AdHocQuerySplittingQueryTestBase` | 10 | No query splitting ad hoc fixture. |
| `Microsoft.EntityFrameworkCore.Query.Associations.AssociationsBulkUpdateTestBase`1` | 33 | No association bulk update fixture. |
| `Microsoft.EntityFrameworkCore.Query.Associations.ComplexTableSplitting.ComplexTableSplittingMiscellaneousRelationalTestBase`1` | 1 | No dedicated association miscellaneous fixture. |
| `Microsoft.EntityFrameworkCore.Query.Associations.Navigations.NavigationsMiscellaneousRelationalTestBase`1` | 1 | No dedicated association miscellaneous fixture. |
| `Microsoft.EntityFrameworkCore.Query.Associations.OwnedJson.OwnedJsonBulkUpdateRelationalTestBase`1` | 3 | No owned JSON bulk update fixture. |
| `Microsoft.EntityFrameworkCore.Query.Associations.OwnedNavigations.OwnedNavigationsMiscellaneousRelationalTestBase`1` | 1 | No dedicated association miscellaneous fixture. |
| `Microsoft.EntityFrameworkCore.Query.Associations.OwnedTableSplitting.OwnedTableSplittingMiscellaneousRelationalTestBase`1` | 1 | No dedicated association miscellaneous fixture. |
| `Microsoft.EntityFrameworkCore.Query.FiltersInheritanceQueryTestBase`1` | 11 | No inheritance filter query fixture. |
| `Microsoft.EntityFrameworkCore.Query.FromSqlSprocQueryTestBase`1` | 24 | No stored procedure query fixture. |
| `Microsoft.EntityFrameworkCore.Query.MappingQueryTestBase`1` | 4 | No mapping query fixture. |
| `Microsoft.EntityFrameworkCore.Query.NorthwindEFPropertyIncludeQueryTestBase`1` | 1 | No EF property include fixture. |
| `Microsoft.EntityFrameworkCore.Query.SpatialQueryTestBase`1` | 84 | No spatial type mapping or spatial test fixture. |
| `Microsoft.EntityFrameworkCore.Query.SqlExecutorTestBase`1` | 14 | No SQL executor fixture. |
| `Microsoft.EntityFrameworkCore.Query.TPCInheritanceQueryTestBase`1` | 1 | No TPC inheritance query fixture. |
| `Microsoft.EntityFrameworkCore.Query.Translations.Operators.LogicalOperatorTranslationsTestBase`1` | 6 | No standalone operator translation fixture. |
| `Microsoft.EntityFrameworkCore.Query.Translations.Operators.MiscellaneousOperatorTranslationsTestBase`1` | 2 | No standalone operator translation fixture. |
| `Microsoft.EntityFrameworkCore.Query.UdfDbFunctionTestBase`1` | 106 | No database function fixture and registration. |
| `Microsoft.EntityFrameworkCore.QueryExpressionInterceptionTestBase` | 4 | No query expression interception fixture. |
| `Microsoft.EntityFrameworkCore.RelationalComplianceTestBase` | 1 | No provider compliance fixture and declared exemptions. |
| `Microsoft.EntityFrameworkCore.SaveChangesInterceptionTestBase` | 6 | No SaveChanges interception fixture. |
| `Microsoft.EntityFrameworkCore.Scaffolding.CompiledModelRelationalTestBase` | 10 | No compiled model scaffolding fixture. |
| `Microsoft.EntityFrameworkCore.Scaffolding.CompiledModelTestBase` | 4 | No compiled model scaffolding fixture. |
| `Microsoft.EntityFrameworkCore.SeedingTestBase` | 2 | No dedicated seeding fixture. |
| `Microsoft.EntityFrameworkCore.SerializationTestBase`1` | 1 | No serialization fixture. |
| `Microsoft.EntityFrameworkCore.SpatialTestBase`1` | 5 | No spatial type mapping or spatial test fixture. |
| `Microsoft.EntityFrameworkCore.TransactionInterceptionTestBase` | 17 | No transaction interception fixture. |
| `Microsoft.EntityFrameworkCore.TwoDatabasesTestBase` | 3 | No two-database fixture. |
| `Microsoft.EntityFrameworkCore.Update.StoredProcedureUpdateTestBase` | 28 | No stored procedure update mapping or fixture. |
| `Microsoft.EntityFrameworkCore.Update.UpdateSqlGeneratorTestBase` | 14 | No update SQL generator fixture with dialect-specific expectations. |

The inventory command in README.md lists the individual method names. These methods have not been executed through a bound fixture and cannot count as passes.

"""Render the reflection inventory without treating missing fixtures as passes."""
import json
import sys
from pathlib import Path

inventory = json.loads(Path(sys.argv[1]).read_text(encoding='utf-8'))
reasons = {
    'MigrationsInfrastructureTestBase': 'Four abstract historical-model diff tests require the EF 2.1/2.2/3.0 Identity snapshots and provider-specific snapshot models. The fixture also requires ExecuteSqlAsync. The SQLite reference supplies its own snapshots and SQL script assertions.',
    'MigrationsSqlGeneratorTestBase': 'The upstream base explicitly requires overriding every virtual SQL test and supplying a geometry collection store type. No independently verified TrixDB SQL baselines exist for those operations.',
    'FromSqlSprocQueryTestBase': 'Requires concrete stored-procedure names, arguments and seeded Northwind procedures. The TrixDB provider has no stored-procedure mapping or verified procedure fixture.',
    'SpatialQueryTestBase': 'Requires spatial model mappings and geometry operations for NetTopologySuite types. The TrixDB EF provider does not register spatial type mappings.',
    'SpatialTestBase': 'Requires NetTopologySuite geometry mappings and change-tracking comparers. The TrixDB EF provider does not register these mappings.',
    'SqlExecutorTestBase': 'Requires provider procedure SQL names and a DbParameter factory for the Northwind procedure scenarios. No verified TrixDB procedure fixture exists.',
    'UdfDbFunctionTestBase': 'Requires the fixture to create and map database functions used by the test model, including scalar and table-valued functions. No TrixDB function DDL and execution fixture has been established; the SQLite compliance suite also excludes this base.',
    'StoredProcedureUpdateTestBase': 'All 28 tests are abstract and require provider-specific procedure creation SQL and concurrency-token configuration. The TrixDB update provider has no stored-procedure command mapping.',
    'UpdateSqlGeneratorTestBase': 'The base requires provider-specific SQL verification methods, a SQL generator and a rows-affected contract. Independently verified TrixDB SQL expectations have not been established for these cases.',
}
rows = []
for group in inventory['uncoveredMethods']:
    name = group['type']
    matches = [(key, reason) for key, reason in reasons.items() if key in name]
    reason = max(matches, key=lambda p: len(p[0]))[1] if matches else 'No concrete provider fixture binds these methods.'
    rows.append(f"| ``{name}`` | {len(group['methods'])} | {reason} |")
print('# Unwired EF Core 10.0.4 specification methods\n')
print(f"{inventory['uniqueUpstreamTestMethods'] - inventory['coveredUniqueTestMethods']} distinct method definitions lack a concrete provider binding. These are not test-case counts. Inherited methods may occur in several suites. The reasons below describe the missing harness or capability, not an upstream exemption.\n")
print('| Declaring type | Methods | Missing coverage |\n|---|---:|---|')
print('\n'.join(rows))
print('\nThe inventory command in README.md lists the individual method names. `uncovered-methods.json` records the names for this snapshot. These methods have not been executed through a bound fixture and cannot count as passes.')

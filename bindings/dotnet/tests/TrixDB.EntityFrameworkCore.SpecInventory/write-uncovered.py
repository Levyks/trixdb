"""Render the reflection inventory without treating missing fixtures as passes."""
import json
import sys
from pathlib import Path

inventory = json.loads(Path(sys.argv[1]).read_text(encoding='utf-8'))
reasons = {
    'AdHocMiscellaneousQuery': 'No dedicated ad hoc fixture or its per-test store setup.',
    'ApiConsistency': 'No provider-specific API consistency fixture and assembly selection.',
    'BadDataJson': 'No malformed JSON deserialization fixture.',
    'CommandInterception': 'No command interception fixture and event assertions.',
    'Compliance': 'No provider compliance fixture and declared exemptions.',
    'ConferencePlanner': 'No ConferencePlanner store fixture.',
    'ConnectionInterception': 'No connection interception fixture and event assertions.',
    'DataBinding': 'No data-binding fixture for the provider.',
    'EntityFrameworkServiceCollectionExtensions': 'No service registration test fixture.',
    'LazyLoadProxy': 'No proxy-enabled fixture or proxy integration.',
    'Logging': 'No logging fixture with expected event baselines.',
    'ManyToMany': 'No many-to-many loading fixture and seed data.',
    'MaterializationInterception': 'No materialization interception fixture.',
    'MigrationsInfrastructure': 'No dedicated migrations infrastructure fixture.',
    'MigrationsSqlGenerator': 'No SQL generator test fixture with dialect-specific expectations.',
    'MonsterFixup': 'No MonsterFixup store fixture.',
    'MusicStore': 'No MusicStore store fixture.',
    'OverzealousInitialization': 'No initialization regression fixture.',
    'ProxyGraphUpdates': 'No proxy-enabled graph update fixture.',
    'AdHocQuerySplitting': 'No query splitting ad hoc fixture.',
    'AssociationsBulkUpdate': 'No association bulk update fixture.',
    'MiscellaneousRelational': 'No dedicated association miscellaneous fixture.',
    'OwnedJsonBulkUpdate': 'No owned JSON bulk update fixture.',
    'FiltersInheritance': 'No inheritance filter query fixture.',
    'FromSqlSproc': 'No stored procedure query fixture.',
    'MappingQuery': 'No mapping query fixture.',
    'NorthwindEFPropertyInclude': 'No EF property include fixture.',
    'Spatial': 'No spatial type mapping or spatial test fixture.',
    'SqlExecutor': 'No SQL executor fixture.',
    'TPCInheritanceQuery': 'No TPC inheritance query fixture.',
    'OperatorTranslations': 'No standalone operator translation fixture.',
    'UdfDbFunction': 'No database function fixture and registration.',
    'QueryExpressionInterception': 'No query expression interception fixture.',
    'SaveChangesInterception': 'No SaveChanges interception fixture.',
    'CompiledModel': 'No compiled model scaffolding fixture.',
    'Seeding': 'No dedicated seeding fixture.',
    'Serialization': 'No serialization fixture.',
    'TransactionInterception': 'No transaction interception fixture.',
    'TwoDatabases': 'No two-database fixture.',
    'StoredProcedureUpdate': 'No stored procedure update mapping or fixture.',
    'UpdateSqlGenerator': 'No update SQL generator fixture with dialect-specific expectations.',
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

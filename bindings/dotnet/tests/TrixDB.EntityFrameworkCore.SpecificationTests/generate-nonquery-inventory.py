"""Inventory EF Core specification bases from a pinned upstream checkout."""
from pathlib import Path
import re
import subprocess
import sys

root = Path(sys.argv[1])
commit = "9dae88ee8afe88ac03286758b568d628fe05e5c6"
assert subprocess.check_output(["git", "-C", str(root), "rev-parse", "HEAD"], text=True).strip() == commit

# Direct bases and their upstream parent bases.
present = set("""
BuiltInDataTypesTestBase ComplexTypesTrackingTestBase ComplexTypesTrackingRelationalTestBase
CompositeKeyEndToEndTestBase ConvertToProviderTypesTestBase CustomConvertersTestBase
ConcurrencyDetectorEnabledRelationalTestBase ConcurrencyDetectorDisabledRelationalTestBase
ConcurrencyDetectorEnabledTestBase ConcurrencyDetectorDisabledTestBase ConcurrencyDetectorTestBase
DataAnnotationTestBase DataAnnotationRelationalTestBase EntitySplittingTestBase FieldsOnlyLoadTestBase
DesignTimeTestBase NotificationEntitiesTestBase
FindTestBase KeysWithConvertersTestBase LoadTestBase ManyToManyTrackingRelationalTestBase
ModelBuilding101RelationalTestBase OptimisticConcurrencyTestBase OptimisticConcurrencyRelationalTestBase
PropertyValuesTestBase PropertyValuesRelationalTestBase StoreGeneratedFixupTestBase
StoreGeneratedFixupRelationalTestBase StoreGeneratedTestBase StoreValueGenerationTestBase
TableSplittingTestBase TransactionTestBase UpdatesTestBase UpdatesRelationalTestBase
ValueConvertersEndToEndTestBase WithConstructorsTestBase MigrationsTestBase
RelationalTypeTestBase TypeTestBase
FiltersInheritanceBulkUpdatesTestBase FiltersInheritanceBulkUpdatesRelationalTestBase
InheritanceBulkUpdatesTestBase InheritanceBulkUpdatesRelationalTestBase
BulkUpdatesTestBase NorthwindBulkUpdatesTestBase NorthwindBulkUpdatesRelationalTestBase
TPCFiltersInheritanceBulkUpdatesTestBase TPCInheritanceBulkUpdatesTestBase
TPHInheritanceBulkUpdatesTestBase TPTFiltersInheritanceBulkUpdatesTestBase TPTInheritanceBulkUpdatesTestBase
""".split())
lines = [
    "# EF Core non-query specification inventory", "",
    f"Source: Microsoft EF Core 10.0.4, commit `{commit}`. This inventory covers public abstract "
    "`*TestBase` classes in the two specification projects, excluding paths containing Query. "
    "Bulk update bases are included. The query inventory is separate. Other upstream classes and "
    "provider-specific suites are outside this inventory.", "",
    "Present means a fixture inherits the base directly or through a derived base. It does not mean "
    "all tests pass or every concrete suite is covered. Report results and upstream skips separately.", "",
    "| Base | Fixture | Source |", "| --- | --- | --- |",
]
for folder in ["EFCore.Specification.Tests", "EFCore.Relational.Specification.Tests"]:
    base = root / "test" / folder
    for path in sorted(base.rglob("*TestBase.cs")):
        if any("Query" in part for part in path.relative_to(base).parts):
            continue
        for name in re.findall(r"public abstract class (\w+TestBase)(?:<|\s|:)", path.read_text(encoding="utf-8-sig")):
            state = "Present" if name in present else "Missing"
            rel = path.relative_to(root).as_posix()
            lines.append(f"| `{name}` | {state} | [{rel}](https://github.com/dotnet/efcore/blob/{commit}/{rel}) |")
Path(__file__).with_name("NONQUERY-INVENTORY.md").write_text("\n".join(lines) + "\n", encoding="utf-8")

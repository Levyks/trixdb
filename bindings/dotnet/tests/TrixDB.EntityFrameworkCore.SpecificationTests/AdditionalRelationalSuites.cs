// Fixture wiring follows the EF Core 10.0.4 SQLite functional tests (MIT).
using TrixDB.SpecificationTests;

namespace Microsoft.EntityFrameworkCore.Query.Translations.Operators
{
    public class LogicalOperatorTranslationsTrixTest(BasicTypesQueryTrixFixture fixture)
        : LogicalOperatorTranslationsTestBase<BasicTypesQueryTrixFixture>(fixture);
    public class MiscellaneousOperatorTranslationsTrixTest(BasicTypesQueryTrixFixture fixture)
        : MiscellaneousOperatorTranslationsTestBase<BasicTypesQueryTrixFixture>(fixture);
}

namespace Microsoft.EntityFrameworkCore.Query.Associations.ComplexTableSplitting
{
    public class ComplexTableSplittingMiscellaneousTrixTest(ComplexTableSplittingTrixFixture fixture, ITestOutputHelper output)
        : ComplexTableSplittingMiscellaneousRelationalTestBase<ComplexTableSplittingTrixFixture>(fixture, output);
    public class ComplexTableSplittingBulkUpdateTrixTest(ComplexTableSplittingTrixFixture fixture, ITestOutputHelper output)
        : ComplexTableSplittingBulkUpdateRelationalTestBase<ComplexTableSplittingTrixFixture>(fixture, output);
}

namespace Microsoft.EntityFrameworkCore.Query.Associations.ComplexJson
{
    public class ComplexJsonBulkUpdateTrixTest(ComplexJsonTrixFixture fixture, ITestOutputHelper output)
        : ComplexJsonBulkUpdateRelationalTestBase<ComplexJsonTrixFixture>(fixture, output);
}

namespace Microsoft.EntityFrameworkCore.Query.Associations.Navigations
{
    public class NavigationsMiscellaneousTrixTest(NavigationsTrixFixture fixture, ITestOutputHelper output)
        : NavigationsMiscellaneousRelationalTestBase<NavigationsTrixFixture>(fixture, output);
}

namespace Microsoft.EntityFrameworkCore.Query.Associations.OwnedNavigations
{
    public class OwnedNavigationsTrixFixture : OwnedNavigationsRelationalFixtureBase
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }
    public class OwnedNavigationsMiscellaneousTrixTest(OwnedNavigationsTrixFixture fixture, ITestOutputHelper output)
        : OwnedNavigationsMiscellaneousRelationalTestBase<OwnedNavigationsTrixFixture>(fixture, output);
}

namespace Microsoft.EntityFrameworkCore.Query.Associations.OwnedTableSplitting
{
    public class OwnedTableSplittingTrixFixture : OwnedTableSplittingRelationalFixtureBase
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }
    public class OwnedTableSplittingMiscellaneousTrixTest(OwnedTableSplittingTrixFixture fixture, ITestOutputHelper output)
        : OwnedTableSplittingMiscellaneousRelationalTestBase<OwnedTableSplittingTrixFixture>(fixture, output);
}

namespace Microsoft.EntityFrameworkCore.Query.Associations.OwnedJson
{
    public class OwnedJsonBulkUpdateTrixTest(OwnedJsonTrixFixture fixture, ITestOutputHelper output)
        : OwnedJsonBulkUpdateRelationalTestBase<OwnedJsonTrixFixture>(fixture, output);
}

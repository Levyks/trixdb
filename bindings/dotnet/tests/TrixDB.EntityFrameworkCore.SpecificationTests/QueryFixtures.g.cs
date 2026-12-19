// Generated from the EF Core 10.0.4 SQLite fixture declarations (MIT). See generate-query-suites.py.
namespace Microsoft.EntityFrameworkCore.Query.Translations {
public class BasicTypesQueryTrixFixture : BasicTypesQueryFixtureBase , ITestSqlLoggerFactory
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    public TestSqlLoggerFactory TestSqlLoggerFactory => (TestSqlLoggerFactory)ListLoggerFactory;
}
}
namespace Microsoft.EntityFrameworkCore.Query.Associations.ComplexJson {
public class ComplexJsonTrixFixture : ComplexJsonRelationalFixtureBase
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class ComplexNavigationsQueryTrixFixture : ComplexNavigationsQueryRelationalFixtureBase
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class ComplexNavigationsSharedTypeQueryTrixFixture : ComplexNavigationsSharedTypeQueryRelationalFixtureBase
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query.Associations.ComplexTableSplitting {
public class ComplexTableSplittingTrixFixture : ComplexTableSplittingRelationalFixtureBase
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class CompositeKeysQueryTrixFixture : CompositeKeysQueryRelationalFixtureBase
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class GearsOfWarQueryTrixFixture : GearsOfWarQueryRelationalFixture
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class ManyToManyQueryTrixFixture : ManyToManyQueryRelationalFixture
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query.Associations.Navigations {
public class NavigationsTrixFixture : NavigationsRelationalFixtureBase
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class NorthwindQueryTrixFixture<TModelCustomizer> : NorthwindQueryRelationalFixture<TModelCustomizer>
    where TModelCustomizer : ITestModelCustomizer, new()
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class NullSemanticsQueryTrixFixture : NullSemanticsQueryFixtureBase
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class OptionalDependentQueryTrixFixture : OptionalDependentQueryFixtureBase
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query.Associations.OwnedJson {
public class OwnedJsonTrixFixture : OwnedJsonRelationalFixtureBase
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class TPCGearsOfWarQueryTrixFixture : TPCGearsOfWarQueryRelationalFixture
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class TPCManyToManyQueryTrixFixture : TPCManyToManyQueryRelationalFixture
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class TPHInheritanceQueryTrixFixture : TPHInheritanceQueryFixture
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class TPTGearsOfWarQueryTrixFixture : TPTGearsOfWarQueryRelationalFixture
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class TPTInheritanceQueryTrixFixture : TPTInheritanceQueryFixture
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}
namespace Microsoft.EntityFrameworkCore.Query {
public class TPTManyToManyQueryTrixFixture : TPTManyToManyQueryRelationalFixture
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
}

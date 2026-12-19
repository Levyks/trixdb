// EF Core 10.0.4 fixture declarations, adapted from the MIT-licensed SQLite provider.
namespace Microsoft.EntityFrameworkCore.Query;
public class PrimitiveCollectionsTrixFixture : PrimitiveCollectionsQueryTestBase<PrimitiveCollectionsTrixFixture>.PrimitiveCollectionsQueryFixtureBase, ITestSqlLoggerFactory
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    public TestSqlLoggerFactory TestSqlLoggerFactory => (TestSqlLoggerFactory)ListLoggerFactory;
}
public class OwnedTrixFixture : OwnedQueryRelationalTestBase<OwnedTrixFixture>.RelationalOwnedQueryFixture
{
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}


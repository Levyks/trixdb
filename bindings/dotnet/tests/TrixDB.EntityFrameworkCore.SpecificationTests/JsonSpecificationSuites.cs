using TrixDB.SpecificationTests;

namespace Microsoft.EntityFrameworkCore
{
    public class JsonTypesTrixTest(NonSharedFixture fixture) : JsonTypesRelationalTestBase(fixture)
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }
}

namespace Microsoft.EntityFrameworkCore.Update
{
    public class JsonUpdateTrixFixture : JsonUpdateFixtureBase
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }

    public class JsonUpdateTrixTest(JsonUpdateTrixFixture fixture) : JsonUpdateTestBase<JsonUpdateTrixFixture>(fixture)
    {
        protected override void ClearLog() => Fixture.TestSqlLoggerFactory.Clear();
    }

    public class ComplexCollectionJsonUpdateTrixFixture
        : ComplexCollectionJsonUpdateTestBase<ComplexCollectionJsonUpdateTrixFixture>.ComplexCollectionJsonUpdateFixtureBase
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }

    public class ComplexCollectionJsonUpdateTrixTest(ComplexCollectionJsonUpdateTrixFixture fixture)
        : ComplexCollectionJsonUpdateTestBase<ComplexCollectionJsonUpdateTrixFixture>(fixture)
    {
        protected override void ClearLog() => Fixture.TestSqlLoggerFactory.Clear();
    }
}

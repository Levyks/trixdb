using TrixDB.EntityFrameworkCore;

namespace Microsoft.EntityFrameworkCore;

public class TrixApiConsistencyTest(TrixApiConsistencyTest.TestFixture fixture)
    : ApiConsistencyTestBase<TrixApiConsistencyTest.TestFixture>(fixture)
{
    protected override void AddServices(ServiceCollection services) => services.AddEntityFrameworkTrixDB();
    protected override Assembly TargetAssembly => typeof(TrixDbOptions).Assembly;
    public class TestFixture : ApiConsistencyFixtureBase
    {
        public override HashSet<Type> FluentApiTypes { get; } = [typeof(TrixDbOptions), typeof(TrixDbServiceCollectionExtensions)];
    }
}

public class TrixRelationalComplianceTest : RelationalComplianceTestBase
{
    protected override Assembly TargetAssembly => typeof(TrixRelationalComplianceTest).Assembly;
}

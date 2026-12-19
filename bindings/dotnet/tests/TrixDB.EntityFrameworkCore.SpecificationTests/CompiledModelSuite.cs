// Fixture wiring follows the EF Core 10.0.4 SQLite functional test (MIT).
using TrixDB.SpecificationTests;

namespace Microsoft.EntityFrameworkCore.Scaffolding;

public class CompiledModelTrixTest(NonSharedFixture fixture) : CompiledModelRelationalTestBase(fixture)
{
    protected override TestHelpers TestHelpers => TrixTestHelpers.Instance;
    protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
}

using TrixDB.EntityFrameworkCore;
using TrixDB.SpecificationTests;

namespace Microsoft.EntityFrameworkCore.Query;

public class AdHocMiscellaneousQueryTrixTest(NonSharedFixture fixture)
    : AdHocMiscellaneousQueryRelationalTestBase(fixture)
{
    protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;

    protected override DbContextOptionsBuilder SetParameterizedCollectionMode(
        DbContextOptionsBuilder builder, ParameterTranslationMode mode)
    {
        var extension = builder.Options.FindExtension<TrixDbOptionsExtension>()!;
        ((IDbContextOptionsBuilderInfrastructure)builder).AddOrUpdateExtension(extension.WithUseParameterizedCollectionMode(mode));
        return builder;
    }

    protected override async Task Seed2951(Context2951 context)
    {
        await context.Database.ExecuteSqlRawAsync("CREATE TABLE ZeroKey (Id int)");
        await context.Database.ExecuteSqlRawAsync("INSERT INTO ZeroKey VALUES (NULL)");
    }
}

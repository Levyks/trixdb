using TrixDB.SpecificationTests;

namespace Microsoft.EntityFrameworkCore;

public abstract class TrixFieldMappingTestBase<TFixture>(TFixture fixture) : FieldMappingTestBase<TFixture>(fixture)
    where TFixture : TrixFieldMappingTestBase<TFixture>.TrixFieldMappingFixtureBase, new()
{
    protected override void UseTransaction(DatabaseFacade facade, IDbContextTransaction transaction)
        => facade.UseTransaction(transaction.GetDbTransaction());

    public abstract class TrixFieldMappingFixtureBase : FieldMappingFixtureBase
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }
}

public class DefaultFieldMappingTrixTest(DefaultFieldMappingTrixTest.TestFixture fixture)
    : TrixFieldMappingTestBase<DefaultFieldMappingTrixTest.TestFixture>(fixture)
{
    public class TestFixture : TrixFieldMappingFixtureBase;
}

public class EnforceFieldMappingTrixTest(EnforceFieldMappingTrixTest.TestFixture fixture)
    : TrixFieldMappingTestBase<EnforceFieldMappingTrixTest.TestFixture>(fixture)
{
    public class TestFixture : TrixFieldMappingFixtureBase
    {
        protected override string StoreName => nameof(EnforceFieldMappingTrixTest);
        protected override void OnModelCreating(ModelBuilder modelBuilder, DbContext context)
        {
            modelBuilder.UsePropertyAccessMode(PropertyAccessMode.Field);
            base.OnModelCreating(modelBuilder, context);
        }
    }
}

public class QueryFieldMappingTrixTest(QueryFieldMappingTrixTest.TestFixture fixture)
    : TrixFieldMappingTestBase<QueryFieldMappingTrixTest.TestFixture>(fixture)
{
    public class TestFixture : TrixFieldMappingFixtureBase
    {
        protected override string StoreName => nameof(QueryFieldMappingTrixTest);
        protected override void OnModelCreating(ModelBuilder modelBuilder, DbContext context)
        {
            modelBuilder.UsePropertyAccessMode(PropertyAccessMode.FieldDuringConstruction);
            base.OnModelCreating(modelBuilder, context);
        }
    }
}

public class EnforcePropertyMappingTrixTest(EnforcePropertyMappingTrixTest.TestFixture fixture)
    : TrixFieldMappingTestBase<EnforcePropertyMappingTrixTest.TestFixture>(fixture)
{
    public class TestFixture : TrixFieldMappingFixtureBase
    {
        protected override string StoreName => nameof(EnforcePropertyMappingTrixTest);
        protected override void OnModelCreating(ModelBuilder modelBuilder, DbContext context)
        {
            modelBuilder.UsePropertyAccessMode(PropertyAccessMode.Property);
            base.OnModelCreating(modelBuilder, context);
        }
    }
}

// Fixture configuration follows EF Core 10.0.4's MIT-licensed SQLite fixtures.
using Microsoft.EntityFrameworkCore.TestModels.ManyToManyFieldsModel;
using TrixDB.EntityFrameworkCore;
using TrixDB.SpecificationTests;

namespace Microsoft.EntityFrameworkCore
{
    public class ManyToManyFieldsLoadTrixTest(ManyToManyFieldsLoadTrixTest.TestFixture fixture)
        : ManyToManyFieldsLoadTestBase<ManyToManyFieldsLoadTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : ManyToManyFieldsLoadFixtureBase, ITestSqlLoggerFactory
        {
            public TestSqlLoggerFactory TestSqlLoggerFactory => (TestSqlLoggerFactory)ListLoggerFactory;
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
            protected override void OnModelCreating(ModelBuilder builder, DbContext context)
            {
                base.OnModelCreating(builder, context);
                builder.Entity<JoinOneSelfPayload>().Property(e => e.Payload).HasDefaultValueSql("CURRENT_TIMESTAMP");
                builder.SharedTypeEntity<Dictionary<string, object>>("JoinOneToThreePayloadFullShared")
                    .IndexerProperty<string>("Payload").HasDefaultValue("Generated");
                builder.Entity<JoinOneToThreePayloadFull>().Property(e => e.Payload).HasDefaultValue("Generated");
            }
        }
    }

    public class MonsterFixupTrixTest(MonsterFixupTrixTest.TestFixture fixture)
        : MonsterFixupTestBase<MonsterFixupTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : MonsterFixupChangedOnlyFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
            protected override void OnModelCreating<TMessage, TProduct, TProductPhoto, TProductReview, TComputerDetail, TDimensions>(
                ModelBuilder builder)
            {
                base.OnModelCreating<TMessage, TProduct, TProductPhoto, TProductReview, TComputerDetail, TDimensions>(builder);
                builder.Entity<TMessage>().HasKey(e => e.MessageId);
                builder.Entity<TProductPhoto>().HasKey(e => e.PhotoId);
                builder.Entity<TProductReview>().HasKey(e => e.ReviewId);
            }
        }
    }
}

namespace Microsoft.EntityFrameworkCore.Query
{
    public class NorthwindEFPropertyIncludeTrixTest(NorthwindQueryTrixFixture<NoopModelCustomizer> fixture)
        : NorthwindEFPropertyIncludeQueryTestBase<NorthwindQueryTrixFixture<NoopModelCustomizer>>(fixture);

    public class MappingQueryTrixTest(MappingQueryTrixTest.TestFixture fixture)
        : MappingQueryTestBase<MappingQueryTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : MappingQueryFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
            protected override string DatabaseSchema => null;
            protected override void OnModelCreating(ModelBuilder builder, DbContext context)
            {
                base.OnModelCreating(builder, context);
                builder.Entity<MappedCustomer>(e =>
                {
                    e.Property(c => c.CompanyName2).Metadata.SetColumnName("CompanyName");
                    e.Metadata.SetTableName("Customers");
                });
            }
            protected override async Task SeedAsync(PoolableDbContext context)
            {
                var data = Microsoft.EntityFrameworkCore.TestModels.Northwind.NorthwindData.Instance;
                context.Set<MappedCustomer>().AddRange(data.Customers.Select(c => new MappedCustomer
                    { CustomerID = c.CustomerID, CompanyName2 = c.CompanyName }));
                context.Set<MappedEmployee>().AddRange(data.Employees.Select(e => new MappedEmployee
                    { EmployeeID = e.EmployeeID, City2 = e.City }));
                context.Set<MappedOrder>().AddRange(data.Orders.Select(o => new MappedOrder
                    { OrderID = o.OrderID, ShipVia2 = (ShipVia?)o.ShipVia }));
                await context.SaveChangesAsync();
            }
        }
    }

    public class TPCInheritanceTrixFixture : TPCInheritanceQueryFixture
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        public override bool UseGeneratedKeys => false;
    }

    public class TPCInheritanceQueryTrixTest(TPCInheritanceTrixFixture fixture, ITestOutputHelper output)
        : TPCInheritanceQueryTestBase<TPCInheritanceTrixFixture>(fixture, output)
    {
        protected override void UseTransaction(DatabaseFacade facade, IDbContextTransaction transaction)
            => facade.UseTransaction(transaction.GetDbTransaction());
    }

    public class TPHFiltersInheritanceTrixFixture : TPHInheritanceQueryTrixFixture
    {
        public override bool EnableFilters => true;
    }
    public class TPTFiltersInheritanceTrixFixture : TPTInheritanceQueryTrixFixture
    {
        public override bool EnableFilters => true;
    }
    public class TPCFiltersInheritanceTrixFixture : TPCInheritanceTrixFixture
    {
        public override bool EnableFilters => true;
    }
    public class TPHFiltersInheritanceTrixTest(TPHFiltersInheritanceTrixFixture fixture)
        : FiltersInheritanceQueryTestBase<TPHFiltersInheritanceTrixFixture>(fixture);
    public class TPTFiltersInheritanceTrixTest(TPTFiltersInheritanceTrixFixture fixture)
        : TPTFiltersInheritanceQueryTestBase<TPTFiltersInheritanceTrixFixture>(fixture);
    public class TPCFiltersInheritanceTrixTest(TPCFiltersInheritanceTrixFixture fixture)
        : TPCFiltersInheritanceQueryTestBase<TPCFiltersInheritanceTrixFixture>(fixture);

    public class AdHocQuerySplittingTrixTest(NonSharedFixture fixture) : AdHocQuerySplittingQueryTestBase(fixture)
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        protected override DbContextOptionsBuilder SetQuerySplittingBehavior(
            DbContextOptionsBuilder builder, QuerySplittingBehavior behavior)
        {
            var extension = builder.Options.FindExtension<TrixDbOptionsExtension>()!;
            ((IDbContextOptionsBuilderInfrastructure)builder).AddOrUpdateExtension(extension.WithUseQuerySplittingBehavior(behavior));
            return builder;
        }
        protected override DbContextOptionsBuilder ClearQuerySplittingBehavior(DbContextOptionsBuilder builder)
        {
            var extension = builder.Options.FindExtension<TrixDbOptionsExtension>()!
                .WithUseQuerySplittingBehavior(QuerySplittingBehavior.SingleQuery);
            typeof(RelationalOptionsExtension).GetField("_querySplittingBehavior", BindingFlags.NonPublic | BindingFlags.Instance)!
                .SetValue(extension, null);
            ((IDbContextOptionsBuilderInfrastructure)builder).AddOrUpdateExtension(extension);
            return builder;
        }
    }
}

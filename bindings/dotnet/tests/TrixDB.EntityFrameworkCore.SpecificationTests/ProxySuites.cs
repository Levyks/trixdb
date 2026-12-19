// Fixture configuration follows EF Core 10.0.4's MIT-licensed SQLite proxy fixtures.
using TrixDB.SpecificationTests;

namespace Microsoft.EntityFrameworkCore;

public class LazyLoadProxyTrixTest(LazyLoadProxyTrixTest.TestFixture fixture)
    : LazyLoadProxyRelationalTestBase<LazyLoadProxyTrixTest.TestFixture>(fixture)
{
    public class TestFixture : LoadRelationalFixtureBase
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }
}

public abstract class TrixProxyGraphUpdatesBase<TFixture>(TFixture fixture) : ProxyGraphUpdatesTestBase<TFixture>(fixture)
    where TFixture : TrixProxyGraphUpdatesBase<TFixture>.TrixProxyFixtureBase, new()
{
    protected override void UseTransaction(DatabaseFacade facade, IDbContextTransaction transaction)
        => facade.UseTransaction(transaction.GetDbTransaction());

    public abstract class TrixProxyFixtureBase : ProxyGraphUpdatesFixtureBase
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        protected override IServiceCollection AddServices(IServiceCollection services)
            => base.AddServices(services.AddEntityFrameworkProxies());
    }
}

public class ProxyGraphLazyLoadingTrixTest(ProxyGraphLazyLoadingTrixTest.TestFixture fixture)
    : TrixProxyGraphUpdatesBase<ProxyGraphLazyLoadingTrixTest.TestFixture>(fixture)
{
    protected override bool DoesLazyLoading => true;
    protected override bool DoesChangeTracking => false;
    public class TestFixture : TrixProxyFixtureBase
    {
        protected override string StoreName => nameof(ProxyGraphLazyLoadingTrixTest);
        public override DbContextOptionsBuilder AddOptions(DbContextOptionsBuilder builder)
            => base.AddOptions(builder.UseLazyLoadingProxies());
    }
}

public class ProxyGraphChangeTrackingTrixTest(ProxyGraphChangeTrackingTrixTest.TestFixture fixture)
    : TrixProxyGraphUpdatesBase<ProxyGraphChangeTrackingTrixTest.TestFixture>(fixture)
{
    protected override bool DoesLazyLoading => false;
    protected override bool DoesChangeTracking => true;
    public class TestFixture : TrixProxyFixtureBase
    {
        protected override string StoreName => nameof(ProxyGraphChangeTrackingTrixTest);
        public override DbContextOptionsBuilder AddOptions(DbContextOptionsBuilder builder)
            => base.AddOptions(builder.UseChangeTrackingProxies());
    }
}

public class ProxyGraphChangeTrackingAndLazyLoadingTrixTest(ProxyGraphChangeTrackingAndLazyLoadingTrixTest.TestFixture fixture)
    : TrixProxyGraphUpdatesBase<ProxyGraphChangeTrackingAndLazyLoadingTrixTest.TestFixture>(fixture)
{
    protected override bool DoesLazyLoading => true;
    protected override bool DoesChangeTracking => true;
    public class TestFixture : TrixProxyFixtureBase
    {
        protected override string StoreName => nameof(ProxyGraphChangeTrackingAndLazyLoadingTrixTest);
        public override DbContextOptionsBuilder AddOptions(DbContextOptionsBuilder builder)
            => base.AddOptions(builder.UseChangeTrackingProxies().UseLazyLoadingProxies());
    }
}

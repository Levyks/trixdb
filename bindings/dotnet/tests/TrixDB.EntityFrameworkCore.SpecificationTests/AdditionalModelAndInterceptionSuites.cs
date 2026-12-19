// Fixture configuration follows EF Core 10.0.4's MIT-licensed SQLite fixtures.
using TrixDB.EntityFrameworkCore;
using TrixDB.SpecificationTests;

namespace Microsoft.EntityFrameworkCore;

public class DataBindingTrixTest(TrixF1Fixture fixture) : DataBindingTestBase<TrixF1Fixture>(fixture);
public class SerializationTrixTest(TrixF1Fixture fixture) : SerializationTestBase<TrixF1Fixture>(fixture);
public class BadDataJsonDeserializationTrixTest : BadDataJsonDeserializationTestBase
{
    protected override void OnConfiguring(DbContextOptionsBuilder builder)
        => base.OnConfiguring(builder.UseTrixDB($"Data Source=bad_json_{Guid.NewGuid():N};Mode=Memory;Dialect={TrixTestStore.Dialect}"));
}

public class ConferencePlannerTrixTest(ConferencePlannerTrixTest.TestFixture fixture)
    : ConferencePlannerTestBase<ConferencePlannerTrixTest.TestFixture>(fixture)
{
    protected override void UseTransaction(DatabaseFacade facade, IDbContextTransaction transaction)
        => facade.UseTransaction(transaction.GetDbTransaction());
    public class TestFixture : ConferencePlannerFixtureBase
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }
}

public class MusicStoreTrixTest(MusicStoreTrixTest.TestFixture fixture)
    : MusicStoreTestBase<MusicStoreTrixTest.TestFixture>(fixture)
{
    public class TestFixture : MusicStoreFixtureBase
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }
}

public class OverzealousInitializationTrixTest(OverzealousInitializationTrixTest.TestFixture fixture)
    : OverzealousInitializationTestBase<OverzealousInitializationTrixTest.TestFixture>(fixture)
{
    public class TestFixture : OverzealousInitializationFixtureBase
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }
}

public class QueryExpressionInterceptionTrixTest(QueryExpressionInterceptionTrixTest.TestFixture fixture)
    : QueryExpressionInterceptionTestBase(fixture), IClassFixture<QueryExpressionInterceptionTrixTest.TestFixture>
{
    public class TestFixture : InterceptionFixtureBase
    {
        protected override string StoreName => "QueryExpressionInterception";
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        protected override bool ShouldSubscribeToDiagnosticListener => false;
        protected override IServiceCollection InjectInterceptors(IServiceCollection services, IEnumerable<IInterceptor> interceptors)
            => base.InjectInterceptors(services.AddEntityFrameworkTrixDB(), interceptors);
    }
}

public class QueryExpressionInterceptionWithDiagnosticsTrixTest(QueryExpressionInterceptionWithDiagnosticsTrixTest.TestFixture fixture)
    : QueryExpressionInterceptionTestBase(fixture), IClassFixture<QueryExpressionInterceptionWithDiagnosticsTrixTest.TestFixture>
{
    public class TestFixture : InterceptionFixtureBase
    {
        protected override string StoreName => "QueryExpressionInterceptionDiagnostics";
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        protected override bool ShouldSubscribeToDiagnosticListener => true;
        protected override IServiceCollection InjectInterceptors(IServiceCollection services, IEnumerable<IInterceptor> interceptors)
            => base.InjectInterceptors(services.AddEntityFrameworkTrixDB(), interceptors);
    }
}

public class SaveChangesInterceptionTrixTest(SaveChangesInterceptionTrixTest.TestFixture fixture)
    : SaveChangesInterceptionTestBase(fixture), IClassFixture<SaveChangesInterceptionTrixTest.TestFixture>
{
    public class TestFixture : InterceptionFixtureBase
    {
        protected override string StoreName => "SaveChangesInterception";
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        protected override bool ShouldSubscribeToDiagnosticListener => false;
        protected override IServiceCollection InjectInterceptors(IServiceCollection services, IEnumerable<IInterceptor> interceptors)
            => base.InjectInterceptors(services.AddEntityFrameworkTrixDB(), interceptors);
    }
}

public class SaveChangesInterceptionWithDiagnosticsTrixTest(SaveChangesInterceptionWithDiagnosticsTrixTest.TestFixture fixture)
    : SaveChangesInterceptionTestBase(fixture), IClassFixture<SaveChangesInterceptionWithDiagnosticsTrixTest.TestFixture>
{
    public class TestFixture : InterceptionFixtureBase
    {
        protected override string StoreName => "SaveChangesInterceptionDiagnostics";
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        protected override bool ShouldSubscribeToDiagnosticListener => true;
        protected override IServiceCollection InjectInterceptors(IServiceCollection services, IEnumerable<IInterceptor> interceptors)
            => base.InjectInterceptors(services.AddEntityFrameworkTrixDB(), interceptors);
    }
}

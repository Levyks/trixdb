/*
The MIT License (MIT)

Copyright (c) .NET Foundation and Contributors

All rights reserved.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/
using TrixDB;
using TrixDB.EntityFrameworkCore;
namespace Microsoft.EntityFrameworkCore;

public class CommandInterceptionTrixTest(CommandInterceptionTrixTest.FixtureType fixture)
    : CommandInterceptionTestBase(fixture), IClassFixture<CommandInterceptionTrixTest.FixtureType>
{
    public class FixtureType : InterceptionFixtureBase
    {
        protected override string StoreName => "CommandInterception";
        protected override ITestStoreFactory TestStoreFactory => InterceptionStoreFactory.Instance;
        protected override bool ShouldSubscribeToDiagnosticListener => false;
        protected override IServiceCollection InjectInterceptors(IServiceCollection services, IEnumerable<IInterceptor> interceptors)
            => base.InjectInterceptors(services.AddEntityFrameworkTrixDB(), interceptors);
    }
}
public class CommandInterceptionWithDiagnosticsTrixTest(CommandInterceptionWithDiagnosticsTrixTest.FixtureType fixture)
    : CommandInterceptionTestBase(fixture), IClassFixture<CommandInterceptionWithDiagnosticsTrixTest.FixtureType>
{
    public class FixtureType : InterceptionFixtureBase
    {
        protected override string StoreName => "CommandInterceptionDiagnostics";
        protected override ITestStoreFactory TestStoreFactory => InterceptionStoreFactory.Instance;
        protected override bool ShouldSubscribeToDiagnosticListener => true;
        protected override IServiceCollection InjectInterceptors(IServiceCollection services, IEnumerable<IInterceptor> interceptors)
            => base.InjectInterceptors(services.AddEntityFrameworkTrixDB(), interceptors);
    }
}
public class ConnectionInterceptionTrixTest(ConnectionInterceptionTrixTest.FixtureType fixture)
    : ConnectionInterceptionTestBase(fixture), IClassFixture<ConnectionInterceptionTrixTest.FixtureType>
{
    protected override DbContextOptionsBuilder ConfigureProvider(DbContextOptionsBuilder builder)
        => builder.UseTrixDB($"Data Source=Interception;Mode=Memory;Dialect={TrixDB.SpecificationTests.TrixTestStore.Dialect}");
    protected override BadUniverseContext CreateBadUniverse(DbContextOptionsBuilder builder)
        => new(builder.UseTrixDB($"Data Source=invalid;Mode=Invalid;Dialect={TrixDB.SpecificationTests.TrixTestStore.Dialect}").Options);
    public class FixtureType : InterceptionFixtureBase
    {
        protected override string StoreName => "ConnectionInterception";
        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
        protected override bool ShouldSubscribeToDiagnosticListener => false;
        protected override IServiceCollection InjectInterceptors(IServiceCollection services, IEnumerable<IInterceptor> interceptors)
            => base.InjectInterceptors(services.AddEntityFrameworkTrixDB(), interceptors);
    }
}
public class ConnectionInterceptionWithDiagnosticsTrixTest(ConnectionInterceptionWithDiagnosticsTrixTest.FixtureType fixture)
    : ConnectionInterceptionTestBase(fixture), IClassFixture<ConnectionInterceptionWithDiagnosticsTrixTest.FixtureType>
{
    protected override DbContextOptionsBuilder ConfigureProvider(DbContextOptionsBuilder builder)
        => builder.UseTrixDB($"Data Source=Interception;Mode=Memory;Dialect={TrixDB.SpecificationTests.TrixTestStore.Dialect}");
    protected override BadUniverseContext CreateBadUniverse(DbContextOptionsBuilder builder)
        => new(builder.UseTrixDB($"Data Source=invalid;Mode=Invalid;Dialect={TrixDB.SpecificationTests.TrixTestStore.Dialect}").Options);
    public class FixtureType : InterceptionFixtureBase
    {
        protected override string StoreName => "ConnectionInterceptionDiagnostics";
        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
        protected override bool ShouldSubscribeToDiagnosticListener => true;
        protected override IServiceCollection InjectInterceptors(IServiceCollection services, IEnumerable<IInterceptor> interceptors)
            => base.InjectInterceptors(services.AddEntityFrameworkTrixDB(), interceptors);
    }
}
public class TransactionInterceptionTrixTest(TransactionInterceptionTrixTest.FixtureType fixture)
    : TransactionInterceptionTestBase(fixture), IClassFixture<TransactionInterceptionTrixTest.FixtureType>
{
    public class FixtureType : InterceptionFixtureBase
    {
        protected override string StoreName => "TransactionInterception";
        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
        protected override bool ShouldSubscribeToDiagnosticListener => false;
        protected override IServiceCollection InjectInterceptors(IServiceCollection services, IEnumerable<IInterceptor> interceptors)
            => base.InjectInterceptors(services.AddEntityFrameworkTrixDB(), interceptors);
    }
}
public class TransactionInterceptionWithDiagnosticsTrixTest(TransactionInterceptionWithDiagnosticsTrixTest.FixtureType fixture)
    : TransactionInterceptionTestBase(fixture), IClassFixture<TransactionInterceptionWithDiagnosticsTrixTest.FixtureType>
{
    public class FixtureType : InterceptionFixtureBase
    {
        protected override string StoreName => "TransactionInterceptionDiagnostics";
        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
        protected override bool ShouldSubscribeToDiagnosticListener => true;
        protected override IServiceCollection InjectInterceptors(IServiceCollection services, IEnumerable<IInterceptor> interceptors)
            => base.InjectInterceptors(services.AddEntityFrameworkTrixDB(), interceptors);
    }
}
public class MaterializationInterceptionTrixTest(NonSharedFixture fixture)
    : MaterializationInterceptionTestBase<MaterializationInterceptionTrixTest.Library>(fixture)
{
    public class Library(DbContextOptions options) : LibraryContext(options)
    {
        protected override void OnModelCreating(ModelBuilder builder)
        {
            base.OnModelCreating(builder);
            builder.Entity<TestEntity30244>().OwnsMany(e => e.Settings, b => b.ToJson());
        }
    }
    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
}
public class ManyToManyLoadTrixTest(ManyToManyLoadTrixTest.FixtureType fixture)
    : ManyToManyLoadTestBase<ManyToManyLoadTrixTest.FixtureType>(fixture)
{
    public class FixtureType : ManyToManyLoadFixtureBase, ITestSqlLoggerFactory
    {
        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
        public TestSqlLoggerFactory TestSqlLoggerFactory => (TestSqlLoggerFactory)ListLoggerFactory;
    }
}

public class TwoDatabasesTrixTest(TwoDatabasesTrixTest.FixtureType fixture)
    : TwoDatabasesTestBase(fixture), IClassFixture<TwoDatabasesTrixTest.FixtureType>
{
    protected override DbContextOptionsBuilder CreateTestOptions(DbContextOptionsBuilder builder,
        bool withConnectionString = false, bool withNullConnectionString = false)
        => builder.UseTrixDB(withConnectionString && !withNullConnectionString
            ? DummyConnectionString : $"Data Source=twodb;Mode=Memory;Dialect={TrixDB.SpecificationTests.TrixTestStore.Dialect}");
    private static readonly string RunId = Guid.NewGuid().ToString("N");
    protected override TwoDatabasesWithDataContext CreateBackingContext(string databaseName)
        => new(new DbContextOptionsBuilder().UseTrixDB(
            $"Data Source={RunId}_{databaseName};Mode=Memory;Dialect={TrixDB.SpecificationTests.TrixTestStore.Dialect}").Options);
    protected override string DummyConnectionString => $"Data Source=DummyDatabase;Mode=Memory;Dialect={TrixDB.SpecificationTests.TrixTestStore.Dialect}";
    public class FixtureType : ServiceProviderFixtureBase
    {
        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}

public sealed class TrixSpecificationTestHelpers : TestHelpers
{
    public static TrixSpecificationTestHelpers Instance { get; } = new();
    public override IServiceCollection AddProviderServices(IServiceCollection services)
        => services.AddEntityFrameworkTrixDB();
    public override DbContextOptionsBuilder UseProviderOptions(DbContextOptionsBuilder builder)
        => builder.UseTrixDB($"Data Source=service-tests;Mode=Memory;Dialect={TrixDB.SpecificationTests.TrixTestStore.Dialect}");
}
public class TrixServiceCollectionExtensionsTest()
    : RelationalServiceCollectionExtensionsTestBase(TrixSpecificationTestHelpers.Instance);


// The upstream relational harness uses bracket delimiters in raw SQL. Supply the
// dialect's identifier delimiters through its standard test-store hook.
public sealed class InterceptionStoreFactory : RelationalTestStoreFactory
{
    public static InterceptionStoreFactory Instance { get; } = new();
    public override TestStore Create(string name) => new InterceptionStore(name, false);
    public override TestStore GetOrCreate(string name) => new InterceptionStore(name, true);
    public override IServiceCollection AddProviderServices(IServiceCollection services) => services.AddEntityFrameworkTrixDB();
}

public sealed class InterceptionStore : RelationalTestStore
{
    private static readonly System.Collections.Concurrent.ConcurrentDictionary<string, Lazy<TrixDbDataSource>> Sources = new();
    private static readonly string RunId = Guid.NewGuid().ToString("N");
    private static TrixDbDataSource Source(string name, bool shared)
        => Sources.GetOrAdd(RunId + (shared ? name : Guid.NewGuid().ToString("N")),
            _ => new Lazy<TrixDbDataSource>(() => TrixDbDataSource.Create(
                $"Data Source=intercept_{Guid.NewGuid():N};Mode=Memory;Dialect={TrixDB.SpecificationTests.TrixTestStore.Dialect}"))).Value;
    public InterceptionStore(string name, bool shared) : base(name, shared, Source(name, shared).CreateConnection()) { }
    protected override string OpenDelimiter => TrixDB.SpecificationTests.TrixTestStore.Dialect == TrixDbDialect.MySql ? ((char)96).ToString() : ((char)34).ToString();
    protected override string CloseDelimiter => OpenDelimiter;
    public override DbContextOptionsBuilder AddProviderOptions(DbContextOptionsBuilder builder)
        => TrixDB.SpecificationTests.TrixTestStore.UseSingleQuery(builder.UseTrixDB((TrixDbConnection)Connection));
    protected override async Task InitializeAsync(Func<DbContext> createContext, Func<DbContext, Task>? seed, Func<DbContext, Task>? clean)
    {
        using var context = createContext();
        await context.Database.EnsureCreatedAsync();
        if (seed != null) await seed(context);
    }
}
public class SeedingTrixTest : SeedingTestBase
{
    private readonly TrixDB.SpecificationTests.TrixTestStore store = new("Seeding", false);
    protected override TestStore TestStore => store;
    protected override SeedingContext CreateContextWithEmptyDatabase(string testId)
        => new SeedingTrixContext(testId, store);
    private class SeedingTrixContext(string testId, TrixDB.SpecificationTests.TrixTestStore store)
        : SeedingContext(testId)
    {
        protected override void OnConfiguring(DbContextOptionsBuilder builder) => store.AddProviderOptions(builder);
    }
}
public class LoggingTrixTest : LoggingTestBase
{
    protected override string DefaultOptions => $"TrixDB {TrixDB.SpecificationTests.TrixTestStore.Dialect}";
    protected override TestLogger CreateTestLogger() => new TestLogger<TrixDbLoggingDefinitions>();
    protected override string ProviderName => "TrixDB.EntityFrameworkCore";
    protected override string ProviderVersion => typeof(TrixDbOptionsExtension).Assembly
        .GetCustomAttributes(typeof(System.Reflection.AssemblyInformationalVersionAttribute), false)
        .Cast<System.Reflection.AssemblyInformationalVersionAttribute>().Single().InformationalVersion;
    protected override DbContextOptionsBuilder CreateOptionsBuilder(IServiceCollection services)
        => new DbContextOptionsBuilder()
            .UseInternalServiceProvider(services.AddEntityFrameworkTrixDB().BuildServiceProvider(validateScopes: true))
            .UseTrixDB($"Data Source=logging;Mode=Memory;Dialect={TrixDB.SpecificationTests.TrixTestStore.Dialect}");
}

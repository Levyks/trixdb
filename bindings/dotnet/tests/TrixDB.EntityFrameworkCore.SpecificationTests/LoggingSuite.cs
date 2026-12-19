// Fixture wiring follows the EF Core 10.0.4 SQLite functional test (MIT).
using System.Reflection;
using TrixDB.EntityFrameworkCore;
using TrixDB.SpecificationTests;

namespace Microsoft.EntityFrameworkCore;

public sealed class TrixTestOptionsBuilder(DbContextOptionsBuilder builder)
    : RelationalDbContextOptionsBuilder<TrixTestOptionsBuilder, TrixDbOptionsExtension>(builder);

public class LoggingRelationalTrixTest : LoggingRelationalTestBase<TrixTestOptionsBuilder, TrixDbOptionsExtension>
{
    protected override DbContextOptionsBuilder CreateOptionsBuilder(
        IServiceCollection services,
        Action<RelationalDbContextOptionsBuilder<TrixTestOptionsBuilder, TrixDbOptionsExtension>> relationalAction)
    {
        var builder = new DbContextOptionsBuilder()
            .UseInternalServiceProvider(services.AddEntityFrameworkTrixDB().BuildServiceProvider(validateScopes: true))
            .UseTrixDB($"Data Source=logging_{Guid.NewGuid():N};Mode=Memory;Dialect={TrixTestStore.Dialect}");
        relationalAction?.Invoke(new TrixTestOptionsBuilder(builder));
        return builder;
    }

    protected override TestLogger CreateTestLogger() => new TestLogger<TrixDbLoggingDefinitions>();
    protected override string ProviderName => typeof(TrixDbOptionsExtension).Assembly.GetName().Name;
    protected override string ProviderVersion => typeof(TrixDbOptionsExtension).Assembly
        .GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion;
}

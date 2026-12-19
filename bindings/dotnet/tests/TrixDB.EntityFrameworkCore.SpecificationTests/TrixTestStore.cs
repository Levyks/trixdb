using System.Collections.Concurrent;
using TrixDB;
using TrixDB.EntityFrameworkCore;

namespace TrixDB.SpecificationTests;

public sealed class TrixTestStoreFactory : RelationalTestStoreFactory
{
    public static TrixTestStoreFactory Instance { get; } = new();
    public override TestStore Create(string storeName) => new TrixTestStore(storeName, false);
    public override TestStore GetOrCreate(string storeName) => new TrixTestStore(storeName, true);
    public override IServiceCollection AddProviderServices(IServiceCollection services) => services.AddEntityFrameworkTrixDB();
}

public sealed class TrixTestStore : RelationalTestStore
{
    // Each test process owns these in-memory databases. Keep the source alive across
    // pooled context connections and EF's shared-store initialization cache.
    private static readonly ConcurrentDictionary<string, Lazy<TrixDbDataSource>> Sources = new();
    private static readonly string RunId = Guid.NewGuid().ToString("N");
    public static TrixDbDialect Dialect => Enum.Parse<TrixDbDialect>(Environment.GetEnvironmentVariable("TRIXDB_SPEC_DIALECT") ?? "MySql", true);
    private readonly TrixDbDataSource source;

    private static TrixDbDataSource GetSource(string name, bool shared)
    {
        var key = RunId + "_" + (shared ? name : Guid.NewGuid().ToString("N"));
        return Sources.GetOrAdd(key, k => new Lazy<TrixDbDataSource>(() =>
            TrixDbDataSource.Create($"Data Source=spec_{Guid.NewGuid():N};Mode=Memory;Dialect={Dialect}"))).Value;
    }

    public TrixTestStore(string name, bool shared) : this(name, shared, GetSource(name, shared)) { }
    private TrixTestStore(string name, bool shared, TrixDbDataSource source)
        : base(name, shared, source.CreateConnection()) => this.source = source;

    public override DbContextOptionsBuilder AddProviderOptions(DbContextOptionsBuilder builder)
        => builder.UseTrixDB((TrixDbConnection)Connection);

    protected override async Task InitializeAsync(Func<DbContext> createContext, Func<DbContext, Task>? seed, Func<DbContext, Task>? clean)
    {
        using var context = createContext();
        await context.Database.EnsureCreatedAsync();
        if (seed != null) await seed(context);
    }

    public override Task CleanAsync(DbContext context)
        => throw new NotSupportedException("This provider owns the database through its data source.");
}

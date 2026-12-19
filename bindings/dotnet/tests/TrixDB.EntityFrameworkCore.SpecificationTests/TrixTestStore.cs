using System.Collections.Concurrent;
using TrixDB;
using TrixDB.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Infrastructure;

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

    public static DbContextOptionsBuilder UseSingleQuery(DbContextOptionsBuilder builder)
    {
        var extension = builder.Options.FindExtension<TrixDbOptionsExtension>()!;
        ((IDbContextOptionsBuilderInfrastructure)builder).AddOrUpdateExtension(
            (TrixDbOptionsExtension)extension.WithUseQuerySplittingBehavior(QuerySplittingBehavior.SingleQuery));
        return builder;
    }

    public override DbContextOptionsBuilder AddProviderOptions(DbContextOptionsBuilder builder)
        => UseSingleQuery(builder.UseTrixDB((TrixDbConnection)Connection));

    protected override async Task InitializeAsync(Func<DbContext> createContext, Func<DbContext, Task>? seed, Func<DbContext, Task>? clean)
    {
        using var context = createContext();
        // A non-shared fixture may initialize several different models in the
        // same store. EnsureCreated alone sees existing tables and skips the model.
        if (!Shared)
        {
            if (clean != null) await clean(context);
            await CleanAsync(context);
        }
        await context.Database.EnsureCreatedAsync();
        if (seed != null) await seed(context);
    }

    public override async Task CleanAsync(DbContext context)
    {
        // Every store is owned by this test process. Drop dependents before their
        // principals so cleanup exercises the same FK rules as normal commands.
        var connection = (TrixDbConnection)context.Database.GetDbConnection();
        bool opened = connection.State != System.Data.ConnectionState.Open;
        if (opened) await connection.OpenAsync();
        try
        {
            var tables = connection.GetSchema("Tables").Rows.Cast<System.Data.DataRow>()
                .Select(r => (Schema: Convert.ToString(r["TABLE_SCHEMA"])!, Name: Convert.ToString(r["TABLE_NAME"])!))
                .Where(t => !string.IsNullOrEmpty(t.Name)).ToHashSet();
            var references = connection.GetSchema("ForeignKeys").Rows.Cast<System.Data.DataRow>()
                .Where(r => r["REFERENCED_TABLE_NAME"] is not DBNull)
                .Select(r => (Child: (Convert.ToString(r["TABLE_SCHEMA"])!, Convert.ToString(r["TABLE_NAME"])!),
                    Parent: (Convert.ToString(r["REFERENCED_TABLE_SCHEMA"])!, Convert.ToString(r["REFERENCED_TABLE_NAME"])!)))
                .Where(r => r.Child != r.Parent).Distinct().ToArray();
            var sql = context.GetService<ISqlGenerationHelper>();
            while (tables.Count != 0)
            {
                var removable = tables.Where(t => !references.Any(r => r.Parent == t && tables.Contains(r.Child))).ToArray();
                if (removable.Length == 0) throw new InvalidOperationException("Cannot clean cyclic table references.");
                foreach (var table in removable)
                {
                    using var command = connection.CreateCommand();
                    command.CommandText = "DROP TABLE " + (table.Schema.Equals("DEFAULT", StringComparison.OrdinalIgnoreCase)
                        ? sql.DelimitIdentifier(table.Name) : sql.DelimitIdentifier(table.Name, table.Schema));
                    await command.ExecuteNonQueryAsync();
                    tables.Remove(table);
                }
            }
        }
        finally { if (opened) await connection.CloseAsync(); }
    }
}

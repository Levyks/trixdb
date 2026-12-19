using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Infrastructure;
using Microsoft.Extensions.DependencyInjection;
using TrixDB;

namespace TrixDB.EntityFrameworkCore;

public static class TrixDbOptions
{
    public static DbContextOptionsBuilder UseTrixDB(this DbContextOptionsBuilder builder, TrixDbConnection connection)
    {
        ArgumentNullException.ThrowIfNull(connection);
        var extension = builder.Options.FindExtension<TrixDbOptionsExtension>() ?? new TrixDbOptionsExtension();
        ((IDbContextOptionsBuilderInfrastructure)builder).AddOrUpdateExtension(extension.WithExistingConnection(connection));
        return builder;
    }

    public static DbContextOptionsBuilder UseTrixDB(this DbContextOptionsBuilder builder, string connectionString)
    {
        var settings = new System.Data.Common.DbConnectionStringBuilder { ConnectionString = connectionString };
        if (!settings.TryGetValue("Dialect", out var value) || !Enum.TryParse<TrixDbDialect>(Convert.ToString(value), true, out var dialect))
            throw new ArgumentException("An explicit TrixDB dialect is required.", nameof(connectionString));
        var extension = builder.Options.FindExtension<TrixDbOptionsExtension>() ?? new TrixDbOptionsExtension();
        ((IDbContextOptionsBuilderInfrastructure)builder).AddOrUpdateExtension(extension.WithString(connectionString, dialect));
        return builder;
    }
    public static DbContextOptionsBuilder UseTrixDB(this DbContextOptionsBuilder builder,
        TrixDbDataSource source, TrixDbDialect dialect)
    {
        ArgumentNullException.ThrowIfNull(source);
        var extension = builder.Options.FindExtension<TrixDbOptionsExtension>()
            ?? new TrixDbOptionsExtension();
        ((IDbContextOptionsBuilderInfrastructure)builder).AddOrUpdateExtension(extension.WithSource(source, dialect));
        return builder;
    }

    public static DbContextOptionsBuilder<T> UseTrixDB<T>(this DbContextOptionsBuilder<T> builder, string connectionString) where T : DbContext
    {
        UseTrixDB((DbContextOptionsBuilder)builder, connectionString);
        return builder;
    }
    public static DbContextOptionsBuilder<T> UseTrixDB<T>(this DbContextOptionsBuilder<T> builder,
        TrixDbDataSource source, TrixDbDialect dialect) where T : DbContext
    {
        UseTrixDB((DbContextOptionsBuilder)builder, source, dialect);
        return builder;
    }
}

public sealed class TrixDbOptionsExtension : RelationalOptionsExtension
{
    private DbContextOptionsExtensionInfo? info;
    public TrixDbDataSource? Source { get; private set; }
    public string? SourceConnectionString { get; private set; }
    public TrixDbDialect Dialect { get; private set; }
    public TrixDbOptionsExtension() { }
    private TrixDbOptionsExtension(TrixDbOptionsExtension copy) : base(copy)
    {
        Source = copy.Source;
        SourceConnectionString = copy.SourceConnectionString;
        Dialect = copy.Dialect;
    }
    protected override RelationalOptionsExtension Clone() => new TrixDbOptionsExtension(this);
    public TrixDbOptionsExtension WithExistingConnection(TrixDbConnection connection)
    {
        var clone = (TrixDbOptionsExtension)WithConnection(connection);
        clone.Source = null;
        clone.SourceConnectionString = null;
        clone.Dialect = connection.Dialect;
        return clone;
    }
    public TrixDbOptionsExtension WithSource(TrixDbDataSource source, TrixDbDialect dialect)
    {
        if (source.Dialect != dialect) throw new ArgumentException("The EF dialect must match the data source dialect.", nameof(dialect));
        var clone = (TrixDbOptionsExtension)WithConnection(null);
        clone.Source = source;
        clone.SourceConnectionString = null;
        clone.Dialect = dialect;
        return clone;
    }
    public TrixDbOptionsExtension WithString(string connectionString, TrixDbDialect dialect)
    {
        var clone = (TrixDbOptionsExtension)WithConnection(null);
        clone.Source = null;
        clone.SourceConnectionString = connectionString;
        clone.Dialect = dialect;
        return clone;
    }
    public override DbContextOptionsExtensionInfo Info => info ??= new ExtensionInfo(this);
    public override void ApplyServices(IServiceCollection services) => services.AddEntityFrameworkTrixDB();

    private sealed class ExtensionInfo(TrixDbOptionsExtension extension) : RelationalExtensionInfo(extension)
    {
        private TrixDbOptionsExtension Options => (TrixDbOptionsExtension)Extension;
        public override bool IsDatabaseProvider => true;
        public override string LogFragment => $"TrixDB {Options.Dialect} ";
        public override int GetServiceProviderHashCode() => Options.Dialect.GetHashCode();
        public override bool ShouldUseSameServiceProvider(DbContextOptionsExtensionInfo other)
            => other is ExtensionInfo e && e.Options.Dialect == Options.Dialect;
        public override void PopulateDebugInfo(IDictionary<string, string> debugInfo)
            => debugInfo["TrixDB:Dialect"] = Options.Dialect.ToString();
    }
}




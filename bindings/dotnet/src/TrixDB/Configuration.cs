using System.Data.Common;

namespace TrixDB;

public enum TrixDbDialect { MySql, Oracle }

public sealed class TrixDbConnectionStringBuilder : DbConnectionStringBuilder
{
    public TrixDbConnectionStringBuilder() { }
    public TrixDbConnectionStringBuilder(string connectionString) => ConnectionString = connectionString;
    public string DataSource
    {
        get => TryGetValue("Data Source", out var value) ? Convert.ToString(value)! : "";
        set => this["Data Source"] = value;
    }
    public string Mode
    {
        get => TryGetValue("Mode", out var value) ? Convert.ToString(value)! : "File";
        set => this["Mode"] = value;
    }
    public TrixDbDialect Dialect
    {
        get => TryGetValue("Dialect", out var value)
            ? Enum.Parse<TrixDbDialect>(Convert.ToString(value)!, true) : TrixDbDialect.MySql;
        set => this["Dialect"] = value.ToString();
    }
    internal void Validate()
    {
        foreach (string key in Keys)
            if (!key.Equals("Data Source", StringComparison.OrdinalIgnoreCase)
                && !key.Equals("Mode", StringComparison.OrdinalIgnoreCase)
                && !key.Equals("Dialect", StringComparison.OrdinalIgnoreCase))
                throw new ArgumentException($"Unknown connection option: {key}");
        if (string.IsNullOrWhiteSpace(DataSource)) throw new ArgumentException("Data Source is required.");
        if (!Mode.Equals("File", StringComparison.OrdinalIgnoreCase)
            && !Mode.Equals("Memory", StringComparison.OrdinalIgnoreCase))
            throw new ArgumentException("Mode must be File or Memory.");
        if (!Enum.IsDefined(Dialect)) throw new ArgumentException("Invalid dialect.");
    }
}

public sealed class TrixDbProviderFactory : DbProviderFactory
{
    public static readonly TrixDbProviderFactory Instance = new();
    private TrixDbProviderFactory() { }
    public override DbConnection CreateConnection() => new TrixDbConnection();
    public override DbCommand CreateCommand() => new TrixDbCommand();
    public override DbParameter CreateParameter() => new TrixDbParameter();
    public override DbConnectionStringBuilder CreateConnectionStringBuilder() => new TrixDbConnectionStringBuilder();
    public override DbDataSource CreateDataSource(string connectionString) => TrixDbDataSource.Create(connectionString);
}

using System.Data.Common;
using AdoNet.Specification.Tests;
using TrixDB;

namespace TrixDB.AdoNet.Specification.Tests;

// The upstream suite creates connections through the real provider factory.
// Keep each fixture's named memory database alive for its entire test class.
public abstract class TrixFixture : IDbFactoryFixture, IDisposable
{
    private readonly TrixDbDataSource source;
    protected TrixFixture(TrixDbDialect dialect)
    {
        ConnectionString = $"Data Source={Guid.NewGuid():N};Mode=Memory;Dialect={dialect}";
        source = TrixDbDataSource.Create(ConnectionString);
    }
    public DbProviderFactory Factory => TrixDbProviderFactory.Instance;
    public string ConnectionString { get; }
    public void Dispose() => source.Dispose();
}

public sealed class MySqlFixture() : TrixFixture(TrixDbDialect.MySql);
public sealed class OracleFixture() : TrixFixture(TrixDbDialect.Oracle);

public sealed class MySqlConnections(MySqlFixture f) : ConnectionTestBase<MySqlFixture>(f);
public sealed class OracleConnections(OracleFixture f) : ConnectionTestBase<OracleFixture>(f);
public sealed class MySqlCommands(MySqlFixture f) : CommandTestBase<MySqlFixture>(f);
public sealed class OracleCommands(OracleFixture f) : CommandTestBase<OracleFixture>(f);
public sealed class MySqlParameters(MySqlFixture f) : ParameterTestBase<MySqlFixture>(f);
public sealed class OracleParameters(OracleFixture f) : ParameterTestBase<OracleFixture>(f);
public sealed class MySqlTransactions(MySqlFixture f) : TransactionTestBase<MySqlFixture>(f);
public sealed class OracleTransactions(OracleFixture f) : TransactionTestBase<OracleFixture>(f);
public sealed class MySqlFactory(MySqlFixture f) : DbProviderFactoryTestBase<MySqlFixture>(f);
public sealed class OracleFactory(OracleFixture f) : DbProviderFactoryTestBase<OracleFixture>(f);
public sealed class MySqlConnectionStrings(MySqlFixture f) : ConnectionStringTestBase<MySqlFixture>(f);
public sealed class OracleConnectionStrings(OracleFixture f) : ConnectionStringTestBase<OracleFixture>(f);

using System.Diagnostics.CodeAnalysis;
using System.Data;
using System.Data.Common;
using System.Net;
using TrixDB.Native;

namespace TrixDB;

internal static class DatabaseRegistry
{
    private const uint ExpectedAbiVersion = 4;
    internal sealed class Entry(TrixDatabase database, long? pageCacheBytes = null)
    {
        internal readonly TrixDatabase Database = database;
        internal readonly long? PageCacheBytes = pageCacheBytes;
        internal int References;
    }
    private static readonly object Gate = new();
    private static readonly Dictionary<string, Entry> Entries = new(
        OperatingSystem.IsWindows() ? StringComparer.OrdinalIgnoreCase : StringComparer.Ordinal);

    internal static (string Key, Entry Entry) Acquire(TrixDbConnectionStringBuilder options)
    {
        options.Validate();
        bool memory = options.Mode.Equals("Memory", StringComparison.OrdinalIgnoreCase);
        string name = memory ? options.DataSource : Path.GetFullPath(options.DataSource);
        string key = (memory ? "memory:" : "file:") + name;
        lock (Gate)
        {
            if (!Entries.TryGetValue(key, out var entry))
            {
                try
                {
                    if (TrixNative.TrixdbAbiVersion() != ExpectedAbiVersion)
                        throw new InvalidOperationException("TrixDB native ABI mismatch.");
                    entry = new Entry(
                        memory ? TrixNative.OpenInMemory() : TrixNative.OpenFileWithOptions(name,
                            new OpenOptions(true, (ulong?)options.PageCacheBytes)),
                        options.PageCacheBytes);
                }
                catch (TrixErrorException e) { throw TrixDbException.From(e); }
                Entries.Add(key, entry);
            }
            else if (!memory && entry.PageCacheBytes != options.PageCacheBytes)
                throw new InvalidOperationException(
                    "The database file is already open with another Page Cache Bytes.");
            entry.References++;
            return (key, entry);
        }
    }

    internal static (string Key, Entry Entry) RegisterFork(TrixDatabase database, string name)
    {
        lock (Gate)
        {
            string key = "memory:" + name;
            if (Entries.ContainsKey(key)) throw new InvalidOperationException("Database name already exists.");
            var entry = new Entry(database) { References = 1 };
            Entries.Add(key, entry);
            return (key, entry);
        }
    }
    internal static void Release((string Key, Entry Entry) lease)
    {
        lock (Gate)
        {
            if (--lease.Entry.References != 0) return;
            Entries.Remove(lease.Key);
            try { lease.Entry.Database.CloseChecked(); }
            catch (TrixErrorException e) { throw TrixDbException.From(e); }
            finally { lease.Entry.Database.Dispose(); }
        }
    }
}

public sealed class TrixDbDataSource : DbDataSource
{
    private readonly string connectionString;
    private readonly (string Key, DatabaseRegistry.Entry Entry) lease;
    private readonly List<TrixDbServer> servers = [];
    private bool disposed;
    private readonly object gate = new();
    private TrixDbDataSource(string value)
    {
        var options = new TrixDbConnectionStringBuilder(value);
        options.Validate();
        connectionString = options.ConnectionString;
        Dialect = options.Dialect;
        lease = DatabaseRegistry.Acquire(options);
    }
    internal TrixDbDataSource(string value, (string Key, DatabaseRegistry.Entry Entry) owned)
    {
        connectionString = value;
        Dialect = new TrixDbConnectionStringBuilder(value).Dialect;
        lease = owned;
    }
    public TrixDbTemplate CaptureTemplate()
    {
        lock (gate)
        {
            ObjectDisposedException.ThrowIf(disposed, this);
            try { return new TrixDbTemplate(lease.Entry.Database.MemoryTemplate(), Dialect); }
            catch (TrixErrorException e) { throw TrixDbException.From(e); }
        }
    }
    /// <summary>
    /// Listens like a MySQL server, on a free port of this computer unless told otherwise.
    /// Only users of the database can log in, see <see cref="EnsureBootstrapAdmin"/>.
    /// </summary>
    public TrixDbServer ServeMySql(IPEndPoint? endPoint = null) =>
        Serve(database => database.ServeMysql(Address(endPoint)));

    /// <summary>
    /// Listens like an Oracle server, on a free port of this computer unless told otherwise.
    /// Only users of the database can log in, see <see cref="EnsureBootstrapAdmin"/>.
    /// </summary>
    public TrixDbServer ServeOracle(IPEndPoint? endPoint = null, string serviceName = "TRIXDB") =>
        Serve(database => database.ServeTns(Address(endPoint), serviceName));

    /// <summary>Creates an administrator unless there is a user of that name, who stays as it is.</summary>
    public void EnsureBootstrapAdmin(string user, string password)
    {
        lock (gate)
        {
            ObjectDisposedException.ThrowIf(disposed, this);
            try { lease.Entry.Database.EnsureBootstrapAdmin(user, password); }
            catch (TrixErrorException e) { throw TrixDbException.From(e); }
        }
    }

    private static string Address(IPEndPoint? endPoint) => (endPoint ?? new IPEndPoint(IPAddress.Loopback, 0)).ToString();

    private TrixDbServer Serve(Func<TrixDatabase, TrixListener> start)
    {
        lock (gate)
        {
            ObjectDisposedException.ThrowIf(disposed, this);
            try
            {
                var server = new TrixDbServer(this, start(lease.Entry.Database));
                lock (servers) servers.Add(server);
                return server;
            }
            catch (TrixErrorException e) { throw TrixDbException.From(e); }
        }
    }

    internal void Forget(TrixDbServer server)
    {
        lock (servers) servers.Remove(server);
    }

    public static TrixDbDataSource Create(string connectionString) => new(connectionString);
    public TrixDbDialect Dialect { get; }
    [AllowNull]
    public override string ConnectionString => connectionString;
    public new TrixDbConnection CreateConnection()
    {
        lock (gate)
        {
            ObjectDisposedException.ThrowIf(disposed, this);
            return new TrixDbConnection(connectionString, this);
        }
    }
    internal (string Key, DatabaseRegistry.Entry Entry) AcquireConnection()
    {
        lock (gate)
        {
            ObjectDisposedException.ThrowIf(disposed, this);
            return DatabaseRegistry.Acquire(new TrixDbConnectionStringBuilder(connectionString));
        }
    }
    public new TrixDbConnection OpenConnection()
    {
        var connection = CreateConnection();
        try { connection.Open(); return connection; }
        catch { connection.Dispose(); throw; }
    }
    protected override DbConnection CreateDbConnection() => CreateConnection();
    protected override void Dispose(bool disposing)
    {
        if (disposing)
            lock (gate)
            {
                if (!disposed)
                {
                    disposed = true;
                    TrixDbServer[] running;
                    lock (servers) running = [.. servers];
                    try { foreach (var server in running) server.Dispose(); }
                    finally { DatabaseRegistry.Release(lease); }
                }
            }
        base.Dispose(disposing);
    }
}

public sealed partial class TrixDbConnection : DbConnection
{
    private string connectionString;
    private readonly TrixDbDataSource? owner;
    private TrixDbConnectionStringBuilder Options => new(connectionString);
    private (string Key, DatabaseRegistry.Entry Entry)? lease;
    internal TrixSession? Session { get; private set; }
    internal TrixDbTransaction? Transaction { get; set; }
    private ConnectionState state;
    public TrixDbConnection() : this("") { }
    public TrixDbConnection(string connectionString) => this.connectionString = connectionString;
    internal TrixDbConnection(string connectionString, TrixDbDataSource owner) : this(connectionString) => this.owner = owner;
    public TrixDbDialect Dialect => Options.Dialect;
    public object DatabaseIdentity => lease?.Entry ?? throw new InvalidOperationException("Connection is closed.");
    [AllowNull]
    public override string ConnectionString
    {
        get => connectionString;
        set
        {
            if (owner is not null) throw new InvalidOperationException("Connection settings belong to the data source.");
            if (state != ConnectionState.Closed) throw new InvalidOperationException("Connection is open.");
            string candidate = value ?? "";
            var parsed = new TrixDbConnectionStringBuilder(candidate);
            foreach (string key in parsed.Keys)
                if (!key.Equals("Data Source", StringComparison.OrdinalIgnoreCase)
                    && !key.Equals("Mode", StringComparison.OrdinalIgnoreCase)
                    && !key.Equals("Dialect", StringComparison.OrdinalIgnoreCase))
                    throw new ArgumentException($"Unknown connection option: {key}");
            connectionString = candidate;
        }
    }
    public override string Database => Options.DataSource;
    public override string DataSource => Options.DataSource;
    public override string ServerVersion => state == ConnectionState.Open ? TrixNative.TrixdbEngineVersion()
        : throw new InvalidOperationException("Connection is closed.");
    protected override DbProviderFactory DbProviderFactory => TrixDbProviderFactory.Instance;
    public override ConnectionState State => state;
    public override void ChangeDatabase(string databaseName) => throw new NotSupportedException();
    public override void Open()
    {
        if (state != ConnectionState.Closed) throw new InvalidOperationException("Connection is already open.");
        if (string.IsNullOrWhiteSpace(connectionString)) throw new InvalidOperationException("ConnectionString is required.");
        var options = Options;
        var acquired = owner?.AcquireConnection() ?? DatabaseRegistry.Acquire(options);
        try
        {
            Session = acquired.Entry.Database.Connect(new SessionOptions(
                Dialect == TrixDbDialect.Oracle ? SqlDialect.Oracle : SqlDialect.MySql,
                null, null, true, false, null, null, false));
            lease = acquired;
            state = ConnectionState.Open;
            OnStateChange(new StateChangeEventArgs(ConnectionState.Closed, state));
        }
        catch (TrixErrorException e) { DatabaseRegistry.Release(acquired); throw TrixDbException.From(e); }
        catch { DatabaseRegistry.Release(acquired); throw; }
    }
    internal TrixSession RequireSession() => Session ?? throw new InvalidOperationException("Connection is closed.");
    public override void Close()
    {
        if (Session is null) return;
        var session = Session;
        var oldLease = lease;
        Session = null;
        lease = null;
        Transaction?.Invalidate();
        Transaction = null;
        try
        {
            if (session.InTransaction()) session.Rollback();
            session.Release();
        }
        catch (TrixErrorException e) { throw TrixDbException.From(e); }
        finally
        {
            session.Dispose();
            state = ConnectionState.Closed;
            if (oldLease is { } l) DatabaseRegistry.Release(l);
            OnStateChange(new StateChangeEventArgs(ConnectionState.Open, state));
        }
    }
    protected override void Dispose(bool disposing) { if (disposing) Close(); base.Dispose(disposing); }
    protected override DbCommand CreateDbCommand() => new TrixDbCommand { Connection = this };
    protected override DbTransaction BeginDbTransaction(IsolationLevel isolationLevel)
    {
        if (Transaction is not null) throw new InvalidOperationException("Transaction already active.");
        if (isolationLevel is not (IsolationLevel.Unspecified or IsolationLevel.ReadCommitted or IsolationLevel.Serializable))
            throw new NotSupportedException("Only ReadCommitted and Serializable are supported.");
        try
        {
            var session = RequireSession();
            if (isolationLevel != IsolationLevel.Unspecified)
            {
                string level = isolationLevel == IsolationLevel.Serializable ? "SERIALIZABLE" : "READ COMMITTED";
                using var result = session.Execute("SET TRANSACTION ISOLATION LEVEL " + level, []);
            }
            session.SetAutocommit(false);
        }
        catch (TrixErrorException e) { throw TrixDbException.From(e); }
        return Transaction = new TrixDbTransaction(this, isolationLevel == IsolationLevel.Unspecified
            ? (Dialect == TrixDbDialect.MySql ? IsolationLevel.RepeatableRead : IsolationLevel.ReadCommitted)
            : isolationLevel);
    }
}








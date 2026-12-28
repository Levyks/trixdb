using System.Data;
using TrixDB;

PackedRowsGolden.Check();

static void Check(bool ok, string message)
{
    if (!ok) throw new Exception(message);
}
static void Sql(TrixDbConnection connection, string sql)
{
    using var command = connection.CreateCommand();
    command.CommandText = sql;
    command.ExecuteNonQuery();
}
static object? Scalar(TrixDbConnection connection, string sql)
{
    using var command = connection.CreateCommand();
    command.CommandText = sql;
    return command.ExecuteScalar();
}
static void Run(TrixDbDialect dialect, string cs)
{
    using var source = TrixDbDataSource.Create(cs);
    using var connection = source.OpenConnection();
    Sql(connection, "CREATE TABLE sample (id INTEGER PRIMARY KEY, name VARCHAR(40))");
    using (var tx = connection.BeginTransaction(IsolationLevel.Serializable))
    {
        Check(tx.IsolationLevel == IsolationLevel.Serializable, "serializable level");
        using var read = connection.CreateCommand();
        read.Transaction = tx;
        read.CommandText = "SELECT COUNT(*) FROM sample";
        Check(Convert.ToInt64(read.ExecuteScalar()) == 0, "serializable read");
        tx.Rollback();
    }
    using (var tx = connection.BeginTransaction(IsolationLevel.ReadCommitted))
    {
        Check(tx.IsolationLevel == IsolationLevel.ReadCommitted, "read committed level");
        tx.Commit();
    }
    using (var tx = connection.BeginTransaction())
    {
        Check(tx.IsolationLevel == (dialect == TrixDbDialect.MySql
            ? IsolationLevel.RepeatableRead : IsolationLevel.ReadCommitted), "default isolation after explicit transaction");
        tx.Rollback();
    }
    using (var insert = connection.CreateCommand())
    {
        insert.CommandText = dialect == TrixDbDialect.Oracle
            ? "INSERT INTO sample (id, name) VALUES (:id, :name)"
            : "INSERT INTO sample (id, name) VALUES (?, ?)";
        insert.Parameters.Add(new TrixDbParameter("id", 1));
        insert.Parameters.Add(new TrixDbParameter("name", "alpha"));
        insert.Prepare();
        Check(insert.ExecuteNonQuery() == 1, "insert");
        insert.Parameters[0].Value = 2;
        insert.Parameters[1].Value = "beta";
        Check(insert.ExecuteNonQuery() == 1, "prepared reuse");
    }
    using (var tx = connection.BeginTransaction())
    {
        using var batch = connection.CreateCommand();
        batch.Transaction = tx;
        batch.CommandText = dialect == TrixDbDialect.Oracle
            ? "INSERT INTO sample (id, name) VALUES (:id, :name)"
            : "INSERT INTO sample (id, name) VALUES (?, ?)";
        batch.Parameters.Add(new TrixDbParameter("id", null));
        batch.Parameters.Add(new TrixDbParameter("name", null));
        var counts = batch.ExecuteBatch(new object?[][] { new object?[] { 3, "gamma" }, new object?[] { 4, "delta" } });
        Check(counts.SequenceEqual(new ulong[] { 1, 1 }), "batch counts");
        tx.Rollback();
    }
    using (var tx = connection.BeginTransaction())
    {
        using var cmd = connection.CreateCommand();
        cmd.Transaction = tx;
        cmd.CommandText = "UPDATE sample SET name = 'changed' WHERE id = 1";
        Check(cmd.ExecuteNonQuery() == 1, "update");
        tx.Rollback();
    }
    using (var tx = connection.BeginTransaction())
    {
        using var cmd = connection.CreateCommand();
        cmd.Transaction = tx;
        cmd.CommandText = "DELETE FROM sample WHERE id = 2";
        Check(cmd.ExecuteNonQuery() == 1, "delete");
        tx.Commit();
    }
    using (var query = connection.CreateCommand())
    {
        query.CommandText = "SELECT id, name FROM sample ORDER BY id";
        using var reader = query.ExecuteReader();
        Check(reader.FieldCount == 2 && reader.GetSchemaTable()!.Rows.Count == 2, "schema");
        Check(reader.Read() && reader.GetInt32(0) == 1 && reader.GetString(1) == "alpha", "rollback");
        Check(!reader.Read(), "commit");
    }
    if (dialect == TrixDbDialect.MySql)
    {
        Sql(connection, "CREATE TABLE unsigned_values (n BIGINT UNSIGNED)");
        using var insert = connection.CreateCommand();
        insert.CommandText = "INSERT INTO unsigned_values VALUES (?)";
        insert.Parameters.Add(new TrixDbParameter("n", ulong.MaxValue) { DbType = DbType.UInt64 });
        insert.ExecuteNonQuery();
        using var query = connection.CreateCommand();
        query.CommandText = "SELECT n FROM unsigned_values";
        using var reader = query.ExecuteReader();
        Check(reader.GetFieldType(0) == typeof(ulong) && reader.Read() && Equals(reader.GetValue(0), ulong.MaxValue), "unsigned boundary");
    }
    Sql(connection, "CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER, FOREIGN KEY (parent_id) REFERENCES sample(id))");
    var foreignKeys = connection.GetSchema("ForeignKeys");
    Check(foreignKeys.Rows.Cast<DataRow>().Any(r => string.Equals(Convert.ToString(r["TABLE_NAME"]), "child", StringComparison.OrdinalIgnoreCase)
        && string.Equals(Convert.ToString(r["REFERENCED_TABLE_NAME"]), "sample", StringComparison.OrdinalIgnoreCase)), "foreign key metadata");
    using (var cancelled = connection.CreateCommand())
    {
        cancelled.CommandText = "SELECT COUNT(*) FROM sample";
        try { cancelled.ExecuteScalarAsync(new CancellationToken(true)).GetAwaiter().GetResult(); throw new Exception("missing cancellation"); }
        catch (OperationCanceledException) { }
        Check(Convert.ToInt32(cancelled.ExecuteScalarAsync().GetAwaiter().GetResult()) == 1, "async recovery");
    }
    Sql(connection, "CREATE TABLE cancel_rows (id INTEGER PRIMARY KEY)");
    using (var insert = connection.CreateCommand())
    {
        insert.CommandText = dialect == TrixDbDialect.MySql ? "INSERT INTO cancel_rows VALUES (?)" : "INSERT INTO cancel_rows VALUES (:id)";
        insert.Parameters.Add(new TrixDbParameter("id", 0));
        insert.ExecuteBatch(Enumerable.Range(1, 600).Select(i => (IReadOnlyList<object?>)new object?[] { i }).ToArray());
    }
    using (var query = connection.CreateCommand())
    {
        query.CommandText = "SELECT id FROM cancel_rows";
        using var reader = query.ExecuteReader();
        query.Cancel();
        try { reader.Read(); throw new Exception("fetch ignored cancellation"); }
        catch (TrixDbException e) { Check(e.NativeErrorCode == TrixDB.Native.ErrorCode.Cancelled, "fetch cancellation diagnostics"); }
    }
    using (var query = connection.CreateCommand())
    {
        query.CommandText = dialect == TrixDbDialect.MySql
            ? "SELECT id FROM cancel_rows WHERE id >= ? ORDER BY id"
            : "SELECT id FROM cancel_rows WHERE id >= :id ORDER BY id";
        query.Parameters.Add(new TrixDbParameter("id", 1));
        query.Prepare();
        using (var reader = query.ExecuteReader())
        {
            query.Cancel();
            try { reader.Read(); throw new Exception("missing prepared cancellation"); }
            catch (TrixDbException e) { Check(e.NativeErrorCode == TrixDB.Native.ErrorCode.Cancelled, "prepared cancellation"); }
        }
        using var oldCancellation = new CancellationTokenSource();
        using (var previous = query.ExecuteReaderAsync(oldCancellation.Token).GetAwaiter().GetResult())
            Check(previous.Read(), "previous reader");
        using var next = query.ExecuteReader();
        oldCancellation.Cancel();
        Check(next.Read() && next.GetInt32(0) == 1, "prepared cancellation recovery and late cancellation");
    }
    Check(Convert.ToInt32(Scalar(connection, "SELECT COUNT(*) FROM cancel_rows")) == 600, "fetch cancellation recovery");
    foreach (string collection in new[] { "Tables", "Columns", "PrimaryKeys" })
    {
        var schema = connection.GetSchema(collection);
        Check(schema.Rows.Cast<DataRow>().Any(r => string.Equals(Convert.ToString(r["TABLE_NAME"]), "sample", StringComparison.OrdinalIgnoreCase)),
            $"missing {collection} metadata");
    }
    try { Sql(connection, "SELECT missing_column FROM sample"); throw new Exception("missing error"); }
    catch (TrixDbException e) { Check(!string.IsNullOrEmpty(e.SqlState), "diagnostics"); }
    Check(Convert.ToInt32(Scalar(connection, "SELECT COUNT(*) FROM sample")) == 1, "failure recovery");
    using var second = source.OpenConnection();
    Check(Convert.ToInt32(Scalar(second, "SELECT COUNT(*) FROM sample")) == 1, "shared session");
}
using (var native = TrixDB.Native.TrixNative.OpenInMemory())
{
    using var session = native.Connect(new TrixDB.Native.SessionOptions(TrixDB.Native.SqlDialect.MySql, null, null, true, false, null, null, false));
    using var statement = session.Prepare("SELECT 1");
    statement.Release();
    try { statement.Describe(); throw new Exception("released statement remained usable"); }
    catch (TrixDB.Native.TrixErrorException) { }
    session.Release();
    try { session.State(); throw new Exception("released session remained usable"); }
    catch (TrixDB.Native.TrixErrorException) { }
}
for (int iteration = 0; iteration < 20; iteration++)
{
    using var native = TrixDB.Native.TrixNative.OpenInMemory();
    using var session = native.Connect(new TrixDB.Native.SessionOptions(TrixDB.Native.SqlDialect.MySql, null, null, true, false, null, null, false));
    using var statement = session.Prepare("SELECT 1");
    using var start = new ManualResetEventSlim();
    var worker = Task.Run(() =>
    {
        start.Wait();
        for (int i = 0; i < 30; i++)
        {
            try { _ = statement.Describe(); }
            catch (ObjectDisposedException) { return; }
        }
    });
    start.Set();
    GC.Collect();
    statement.Dispose();
    worker.GetAwaiter().GetResult();
}
static object? Ask(System.Data.Common.DbConnection connection, string sql)
{
    using var command = connection.CreateCommand();
    command.CommandText = sql;
    return command.ExecuteScalar();
}

// The drivers of both vendors, against one database of this process.
{
    TrixDbServer stopped;
    using (var source = TrixDbDataSource.Create($"Data Source={Guid.NewGuid():N};Mode=Memory;Dialect=MySql"))
    {
        source.EnsureBootstrapAdmin("APP", "test");
        using var mysql = source.ServeMySql();
        using var oracle = source.ServeOracle();
        string mysqlString = $"Server=127.0.0.1;Port={mysql.Port};Database=app;User ID=APP;Password=test;SslMode=None;Pooling=false";
        string oracleString = $"User Id=APP;Password=test;Data Source=//127.0.0.1:{oracle.Port}/TRIXDB;Pooling=false";
        using (var client = new MySqlConnector.MySqlConnection(mysqlString))
        {
            client.Open();
            Ask(client, "CREATE TABLE served (id INT PRIMARY KEY, name VARCHAR(20))");
            Ask(client, "INSERT INTO served VALUES (1, 'from MySQL')");
        }
        using (var client = new Oracle.ManagedDataAccess.Client.OracleConnection(oracleString))
        {
            client.Open();
            Check(Equals(Ask(client, "SELECT NVL(name, 'nobody') FROM served WHERE ROWNUM = 1"), "from MySQL"), "ODP.NET reads");
            Ask(client, "UPDATE served SET name = 'from Oracle'");
        }
        using (var embedded = source.OpenConnection())
            Check(Equals(Scalar(embedded, "SELECT name FROM app.served"), "from Oracle"), "the provider reads");
        try
        {
            using var wrong = new MySqlConnector.MySqlConnection(mysqlString.Replace("Password=test", "Password=no"));
            wrong.Open();
            Check(false, "a wrong password");
        }
        catch (MySqlConnector.MySqlException) { }
        mysql.Shutdown(TimeSpan.FromSeconds(1));
        mysql.Dispose();
        try
        {
            using var late = new MySqlConnector.MySqlConnection(mysqlString);
            late.Open();
            Check(false, "a stopped server");
        }
        catch (MySqlConnector.MySqlException) { }
        stopped = source.ServeMySql();
    }
    // Its data source stopped it.
    stopped.Dispose();
    Console.WriteLine("Servers passed");
}
foreach (var dialect in new[] { TrixDbDialect.MySql, TrixDbDialect.Oracle })
{
    string name = Guid.NewGuid().ToString("N");
    Run(dialect, $"Data Source={name};Mode=Memory;Dialect={dialect}");
    string dir = Path.Combine(Path.GetTempPath(), "trixdb-dotnet-" + name);
    Directory.CreateDirectory(dir);
    try
    {
        string path = Path.Combine(dir, "test.redb");
        string cs = $"Data Source={path};Mode=File;Dialect={dialect}";
        Run(dialect, cs);
        using var reopened = TrixDbDataSource.Create(cs);
        using var connection = reopened.OpenConnection();
        Check(Convert.ToInt32(Scalar(connection, "SELECT COUNT(*) FROM sample")) == 1, "reopen");
        string small = $"Data Source={Path.Combine(dir, "small.redb")};Mode=File;Dialect={dialect}";
        string cached = small + ";Page Cache Bytes=1048576";
        Run(dialect, cached);
        using var held = TrixDbDataSource.Create(cached);
        using var holder = held.OpenConnection();
        try { TrixDbDataSource.Create(small).Dispose(); Check(false, "another page cache"); }
        catch (InvalidOperationException) { }
    }
    finally { Directory.Delete(dir, recursive: true); }
    using (var seed = TrixDbDataSource.Create($"Data Source={Guid.NewGuid():N};Mode=Memory;Dialect={dialect}"))
    {
        using (var connection = seed.OpenConnection()) Sql(connection, "CREATE TABLE seed_table (id INTEGER PRIMARY KEY)");
        using var template = seed.CaptureTemplate();
        using var fork = template.Fork();
        using var child = fork.OpenConnection();
        Sql(child, "INSERT INTO seed_table VALUES (1)");
        using var original = seed.OpenConnection();
        Check(Convert.ToInt32(Scalar(original, "SELECT COUNT(*) FROM seed_table")) == 0, "template isolation");
    }
    Console.WriteLine($"{dialect} passed");
}

using System.Data;
using TrixDB;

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






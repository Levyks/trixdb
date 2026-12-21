using System.Data;
using System.Data.Common;
using TrixDB;

static string ConnectionString(string path, string mode, TrixDbDialect dialect) =>
    new TrixDbConnectionStringBuilder { DataSource = path, Mode = mode, Dialect = dialect }.ConnectionString;

static void Execute(DbConnection connection, string sql)
{
    using var command = connection.CreateCommand();
    command.CommandText = sql;
    command.ExecuteNonQuery();
}

static void CreateAndWrite(TrixDbDataSource source, TrixDbDialect dialect)
{
    using var connection = source.OpenConnection();
    Execute(connection, "CREATE TABLE aot_items (id INT PRIMARY KEY, v INT NOT NULL)");
    using var transaction = connection.BeginTransaction();
    using var insert = connection.CreateCommand();
    insert.Transaction = transaction;
    insert.CommandText = dialect == TrixDbDialect.MySql
        ? "INSERT INTO aot_items (id, v) VALUES (?, ?)"
        : "INSERT INTO aot_items (id, v) VALUES (:id, :v)";
    var id = insert.CreateParameter();
    id.ParameterName = "id";
    id.DbType = DbType.Int32;
    id.Value = 1;
    insert.Parameters.Add(id);
    var value = insert.CreateParameter();
    value.ParameterName = "v";
    value.DbType = DbType.Int32;
    value.Value = 42;
    insert.Parameters.Add(value);
    insert.Prepare();
    if (insert.ExecuteNonQuery() != 1) throw new Exception("Unexpected insert count.");
    transaction.Commit();
}

static void ReadAndCheck(TrixDbDataSource source, TrixDbDialect dialect)
{
    using var connection = source.OpenConnection();
    using var select = connection.CreateCommand();
    select.CommandText = dialect == TrixDbDialect.MySql
        ? "SELECT v FROM aot_items WHERE id = ?"
        : "SELECT v FROM aot_items WHERE id = :id";
    var id = select.CreateParameter();
    id.ParameterName = "id";
    id.DbType = DbType.Int32;
    id.Value = 1;
    select.Parameters.Add(id);
    select.Prepare();
    using (var reader = select.ExecuteReader())
    {
        using var schema = reader.GetSchemaTable() ?? throw new Exception("Missing schema.");
        Type fieldType = reader.GetFieldType(0);
        if ((Type)schema.Rows[0]["DataType"] != fieldType ||
            (fieldType != typeof(long) && fieldType != typeof(decimal)))
            throw new Exception("Unexpected field type.");
        if (!reader.Read() || reader.GetInt64(0) != 42 || reader.Read())
            throw new Exception("Unexpected result.");
    }
    try
    {
        Execute(connection, "SELECT * FROM aot_missing_table");
        throw new Exception("Expected a database error.");
    }
    catch (TrixDbException) { }
}

string directory = Path.Combine(Path.GetTempPath(), "trixdb-aot-" + Guid.NewGuid().ToString("N"));
Directory.CreateDirectory(directory);
try
{
    foreach (var dialect in new[] { TrixDbDialect.MySql, TrixDbDialect.Oracle })
    {
        using (var memory = TrixDbDataSource.Create(ConnectionString("aot-" + dialect, "Memory", dialect)))
        {
            CreateAndWrite(memory, dialect);
            ReadAndCheck(memory, dialect);
        }
        string file = Path.Combine(directory, dialect + ".trixdb");
        string options = ConnectionString(file, "File", dialect);
        using (var source = TrixDbDataSource.Create(options))
            CreateAndWrite(source, dialect);
        using (var reopened = TrixDbDataSource.Create(options))
            ReadAndCheck(reopened, dialect);
    }
    Console.WriteLine("NativeAOT smoke passed for both dialects, memory and reopened files.");
}
finally
{
    Directory.Delete(directory, recursive: true);
}

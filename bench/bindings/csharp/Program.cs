using System.Data;
using System.Data.Common;
using System.Diagnostics;
using System.Text.Json;
using Microsoft.Data.Sqlite;
using TrixDB;

var options = new Dictionary<string,string>();
for (int i = 0; i < args.Length; i += 2)
{
    if (i + 1 >= args.Length || !options.TryAdd(args[i], args[i+1]))
        throw new ArgumentException("Expected unique option/value pairs");
}
string Get(string key) => options.TryGetValue("--" + key, out var value) ? value : throw new ArgumentException("Missing " + key);
string engine = Get("engine"), mode = Get("mode"), workload = Get("workload"), path = Get("path");
int warmup = int.Parse(Get("warmup")), iterations = int.Parse(Get("iterations"));
if (options.Count != 6 || engine is not ("trixdb" or "sqlite") || mode is not ("memory" or "file")
    || workload is not ("point" or "range100" or "update_commit" or "batch100" or "native_batch100") || warmup < 0 || iterations < 1)
    throw new ArgumentException("Invalid benchmark options");
if (workload == "native_batch100" && engine != "trixdb") throw new ArgumentException("Native batch requires TrixDB");
if (mode == "file" && (File.Exists(path) || Directory.Exists(path) || File.Exists(path + "-wal") || File.Exists(path + "-shm")))
    throw new IOException("Database path must be new");

DbConnection Open()
{
    DbConnection c;
    if (engine == "trixdb")
    {
        var b = new TrixDbConnectionStringBuilder { DataSource = path, Mode = mode == "memory" ? "Memory" : "File", Dialect = TrixDbDialect.MySql };
        c = new TrixDbConnection(b.ConnectionString);
    }
    else
    {
        var b = new SqliteConnectionStringBuilder { DataSource = mode == "memory" ? ":memory:" : path, Pooling = false };
        c = new SqliteConnection(b.ConnectionString);
    }
    c.Open();
    return c;
}
void Sql(DbConnection c, string sql)
{
    using var cmd = c.CreateCommand();
    cmd.CommandText = sql;
    cmd.ExecuteNonQuery();
}
DbCommand Prepare(DbConnection c, string sql, int parameters, DbTransaction? tx = null)
{
    var cmd = c.CreateCommand();
    cmd.CommandText = sql;
    cmd.Transaction = tx;
    for (int n = 0; n < parameters; n++)
    {
        var p = cmd.CreateParameter();
        p.ParameterName = "@p" + n;
        p.DbType = DbType.Int32;
        p.Value = 0;
        cmd.Parameters.Add(p);
    }
    cmd.Prepare();
    return cmd;
}
string P(int n) => engine == "trixdb" ? "?" : "@p" + n;
const int N = 10000;
var expected = new int[N + 1];
for (int id = 1; id <= N; id++) expected[id] = id * 3;
int Id(int i) => 1 + (int)((long)i * 7919 % N);
int Lo(int i) => 1 + (int)((long)i * 7919 % 9901);
using var connection = Open();
if (engine == "sqlite")
{
    if (mode == "file")
    {
        using var wal = connection.CreateCommand();
        wal.CommandText = "PRAGMA journal_mode=WAL";
        if (!string.Equals(Convert.ToString(wal.ExecuteScalar()), "wal", StringComparison.OrdinalIgnoreCase))
            throw new Exception("WAL unavailable");
        Sql(connection, "PRAGMA synchronous=FULL");
        using var sync = connection.CreateCommand();
        sync.CommandText = "PRAGMA synchronous";
        if (Convert.ToInt32(sync.ExecuteScalar()) != 2) throw new Exception("FULL unavailable");
    }
}
Sql(connection, engine == "sqlite" ? "CREATE TABLE bench_items(id INTEGER PRIMARY KEY, v INTEGER NOT NULL)"
    : "CREATE TABLE bench_items(id INT PRIMARY KEY, v INT NOT NULL)");
using (var tx = connection.BeginTransaction())
using (var insert = Prepare(connection, $"INSERT INTO bench_items(id,v) VALUES ({P(0)},{P(1)})", 2, tx))
{
    insert.Transaction = tx;
    for (int id = 1; id <= N; id++)
    {
        insert.Parameters[0].Value = id;
        insert.Parameters[1].Value = id * 3;
        if (insert.ExecuteNonQuery() != 1) throw new Exception("Seed count");
    }
    tx.Commit();
}
string query = workload switch
{
    "point" => $"SELECT v FROM bench_items WHERE id={P(0)}",
    "range100" => $"SELECT id,v FROM bench_items WHERE id>={P(0)} AND id<{P(1)} ORDER BY id",
    _ => $"UPDATE bench_items SET v=v+1 WHERE id={P(0)}"
};
long checksum = 0;
long expectedChecksum = 0;
var latencies = new long[iterations];
long Run(DbCommand cmd, int i)
{
    if (workload is "point" or "range100")
    {
        int lo = workload == "point" ? Id(i) : Lo(i);
        cmd.Parameters[0].Value = lo;
        if (workload == "range100") cmd.Parameters[1].Value = lo + 100;
        long sum = 0;
        int count = 0;
        using var reader = cmd.ExecuteReader();
        while (reader.Read())
        {
            if (workload == "point") sum += reader.GetInt32(0);
            else sum += reader.GetInt32(0) + reader.GetInt32(1);
            count++;
        }
        if (count != (workload == "point" ? 1 : 100)) throw new Exception("Read count");
        return sum;
    }
    using var tx = connection.BeginTransaction();
    cmd.Transaction = tx;
    int size = workload is "batch100" or "native_batch100" ? 100 : 1;
    if (workload == "native_batch100")
    {
        var rows = new IReadOnlyList<object?>[size];
        for (int j = 0; j < size; j++) rows[j] = new object?[] { Id(size * i + j) };
        var counts = ((TrixDbCommand)cmd).ExecuteBatch(rows);
        if (counts.Count != size || counts.Any(n => n != 1)) throw new Exception("Batch counts");
        tx.Commit();
        cmd.Transaction = null;
        return size;
    }
    for (int j = 0; j < size; j++)
    {
        cmd.Parameters[0].Value = Id(size * i + j);
        if (cmd.ExecuteNonQuery() != 1) throw new Exception("Update count");
    }
    tx.Commit();
    cmd.Transaction = null;
    return size;
}
long Model(int i)
{
    if (workload == "point") return expected[Id(i)];
    if (workload == "range100")
    {
        long sum = 0;
        for (int id = Lo(i); id < Lo(i) + 100; id++) sum += id + expected[id];
        return sum;
    }
    int size = workload is "batch100" or "native_batch100" ? 100 : 1;
    for (int j = 0; j < size; j++) expected[Id(size * i + j)]++;
    return size;
}
long total;
bool measureAllocations = Environment.GetEnvironmentVariable("TRIXDB_BENCH_ALLOCATIONS") == "1";
long managedAllocBytes = -1;
using (var cmd = Prepare(connection, query, workload == "range100" ? 2 : 1))
{
    for (int i = 0; i < warmup; i++)
    {
        long actual = Run(cmd, i), model = Model(i);
        if (actual != model) throw new Exception("Warmup mismatch");
    }
    // Time each operation including materialization and transaction acknowledgement.
    long allocatedBefore = measureAllocations ? GC.GetAllocatedBytesForCurrentThread() : 0;
    long start = Stopwatch.GetTimestamp();
    for (int i = 0; i < iterations; i++)
    {
        long t = Stopwatch.GetTimestamp();
        checksum += Run(cmd, i);
        latencies[i] = Stopwatch.GetTimestamp() - t;
    }
    total = Stopwatch.GetTimestamp() - start;
    if (measureAllocations) managedAllocBytes = GC.GetAllocatedBytesForCurrentThread() - allocatedBefore;
    for (int i = 0; i < iterations; i++) expectedChecksum += Model(i);
}
if (checksum != expectedChecksum) throw new Exception("Measured checksum mismatch");
void Verify(DbConnection c)
{
    using var cmd = c.CreateCommand();
    cmd.CommandText = "SELECT id,v FROM bench_items ORDER BY id";
    using var r = cmd.ExecuteReader();
    int id = 0;
    while (r.Read())
    {
        id++;
        if (id > N || r.GetInt32(0) != id || r.GetInt32(1) != expected[id]) throw new Exception("Final state mismatch");
    }
    if (id != N) throw new Exception("Final row count");
}
Verify(connection);
string version = connection.ServerVersion;
if (mode == "file")
{
    connection.Close();
    using var reopened = Open();
    Verify(reopened);
}
Array.Sort(latencies);
long Ns(long ticks) => (long)(ticks * (1_000_000_000.0 / Stopwatch.Frequency));
long Percentile(double p) => Ns(latencies[Math.Max(0, (int)Math.Ceiling(p * iterations) - 1)]);
Console.WriteLine(JsonSerializer.Serialize(new {
    engine, mode, workload, iterations, warmup, total_ns = Ns(total),
    p50_ns = Percentile(.50), p95_ns = Percentile(.95), p99_ns = Percentile(.99),
    checksum, managed_alloc_bytes = managedAllocBytes, runtime_version = Environment.Version.ToString(), engine_version = version
}));


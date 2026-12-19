using System.Data;
using System.Data.Common;
using System.Diagnostics;
using TrixDB;

internal static class WorkloadProfile
{
    internal static void Run(string[] args)
    {
        string workload = args[0];
        bool file = args.Length == 2;
        string path = file ? Path.GetFullPath(args[1]) : "profile-workload";
        if (file && File.Exists(path)) throw new IOException("Profile database must be new.");
        var options = new TrixDbConnectionStringBuilder
            { DataSource = path, Mode = file ? "File" : "Memory", Dialect = TrixDbDialect.MySql };
        using var c = new TrixDbConnection(options.ConnectionString);
        c.Open();
        using var cmd = c.CreateCommand();
        cmd.CommandText = "CREATE TABLE bench_items(id INT PRIMARY KEY, v INT NOT NULL)";
        cmd.ExecuteNonQuery();
        cmd.CommandText = "INSERT INTO bench_items VALUES (?,?)";
        var id = new TrixDbParameter("id", 1) { DbType = DbType.Int32 };
        var val = new TrixDbParameter("v", 3) { DbType = DbType.Int32 };
        cmd.Parameters.Add(id); cmd.Parameters.Add(val);
        cmd.Prepare();
        using (var tx = c.BeginTransaction())
        {
            cmd.Transaction = tx;
            for (int i = 1; i <= 10000; i++)
            {
                id.Value = i; val.Value = i * 3;
                cmd.ExecuteNonQuery();
            }
            tx.Commit(); cmd.Transaction = null;
        }
        cmd.CommandText = workload == "range100"
            ? "SELECT id,v FROM bench_items WHERE id>=? AND id<? ORDER BY id"
            : "UPDATE bench_items SET v=v+1 WHERE id=?";
        cmd.Parameters.Clear();
        cmd.Parameters.Add(id);
        if (workload == "range100") cmd.Parameters.Add(val);
        cmd.Prepare();
        string[] phases = workload == "range100"
            ? ["bind", "execute_reader", "fetch_values", "dispose_reader"]
            : ["begin", "execute_updates", "commit", "dispose"];
        long[] ticks = new long[4], bytes = new long[4];
        long checksum = 0;
        void Mark(int phase, ref long t, ref long b, bool measure)
        {
            long now = Stopwatch.GetTimestamp(), alloc = GC.GetAllocatedBytesForCurrentThread();
            if (measure) { ticks[phase] += now-t; bytes[phase] += alloc-b; }
            t = now; b = alloc;
        }
        int warmup = workload == "range100" ? 300 : 10;
        int count = workload == "range100" ? 1500 : workload == "update_commit" ? 150 : 50;
        for (int round = 0; round < 2; round++)
        {
            bool measure = round == 1;
            int iterations = measure ? count : warmup;
            for (int i = 0; i < iterations; i++)
            {
                long t = Stopwatch.GetTimestamp(), b = GC.GetAllocatedBytesForCurrentThread();
                if (workload == "range100")
                {
                    int lo = 1 + (int)((long)i * 7919 % 9901);
                    id.Value = lo; val.Value = lo + 100;
                    Mark(0, ref t, ref b, measure);
                    var reader = cmd.ExecuteReader();
                    Mark(1, ref t, ref b, measure);
                    int n = 0;
                    while (reader.Read()) { checksum += reader.GetInt32(0) + reader.GetInt32(1); n++; }
                    if (n != 100) throw new Exception("Row count");
                    Mark(2, ref t, ref b, measure);
                    reader.Dispose();
                    Mark(3, ref t, ref b, measure);
                }
                else
                {
                    var tx = c.BeginTransaction(); cmd.Transaction = tx;
                    Mark(0, ref t, ref b, measure);
                    int size = workload == "batch100" ? 100 : 1;
                    for (int j = 0; j < size; j++)
                    {
                        id.Value = 1 + (int)(((long)size * i + j) * 7919 % 10000);
                        if (cmd.ExecuteNonQuery() != 1) throw new Exception("Update count");
                        checksum++;
                    }
                    Mark(1, ref t, ref b, measure);
                    tx.Commit();
                    Mark(2, ref t, ref b, measure);
                    tx.Dispose(); cmd.Transaction = null;
                    Mark(3, ref t, ref b, measure);
                }
            }
        }
        for (int i = 0; i < 4; i++)
            Console.WriteLine($"{workload} {phases[i]} ns/op={ticks[i]*(1e9/Stopwatch.Frequency)/count:F1} bytes/op={(double)bytes[i]/count:F1}");
        Console.WriteLine($"checksum={checksum}");
    }
}

using System.Data;
using System.Diagnostics;
using TrixDB;

if (args.Length > 0 && args[0] is "range100" or "update_commit" or "batch100")
{
    WorkloadProfile.Run(args);
    return;
}

// Diagnostic phase timings include instrumentation overhead. Use the paired
// benchmark for end-to-end comparisons.
using var connection = new TrixDbConnection("Data Source=profile;Mode=Memory;Dialect=MySql");
connection.Open();
foreach (System.Diagnostics.ProcessModule module in Process.GetCurrentProcess().Modules)
    if (module.ModuleName.Contains("trixdb", StringComparison.OrdinalIgnoreCase))
        Console.WriteLine($"Native module {module.FileName}");
using var command = connection.CreateCommand();
command.CommandText = "CREATE TABLE profile_items (id INT PRIMARY KEY, v INT NOT NULL)";
command.ExecuteNonQuery();
command.CommandText = "INSERT INTO profile_items VALUES (?, ?)";
command.Parameters.Add(new TrixDbParameter("id", 1));
command.Parameters.Add(new TrixDbParameter("v", 3));
command.ExecuteNonQuery();
command.Parameters.Clear();
command.CommandText = "SELECT v FROM profile_items WHERE id=?";
var parameter = new TrixDbParameter("id", 1);
if (!args.Contains("--inferred")) parameter.DbType = DbType.Int32;
command.Parameters.Add(parameter);
command.Prepare();
const int warmup = 3000, count = 20000;
long sum = 0;
for (int i = 0; i < warmup; i++)
{
    using var reader = command.ExecuteReader();
    if (!reader.Read()) throw new Exception("Missing row");
    sum += reader.GetInt32(0);
}
var ticks = new long[5];
var bytes = new long[5];
for (int i = 0; i < count; i++)
{
    long t = Stopwatch.GetTimestamp(), b = GC.GetAllocatedBytesForCurrentThread();
    parameter.Value = 1;
    Mark(0, ref t, ref b);
    var reader = command.ExecuteReader();
    Mark(1, ref t, ref b);
    if (!reader.Read()) throw new Exception("Missing row");
    Mark(2, ref t, ref b);
    sum += reader.GetInt32(0);
    Mark(3, ref t, ref b);
    reader.Dispose();
    Mark(4, ref t, ref b);
}
void Mark(int phase, ref long t, ref long b)
{
    long now = Stopwatch.GetTimestamp(), alloc = GC.GetAllocatedBytesForCurrentThread();
    ticks[phase] += now - t; bytes[phase] += alloc - b;
    t = now; b = alloc;
}
string[] names = ["parameter", "execute_reader", "read", "value", "dispose"];
for (int i = 0; i < names.Length; i++)
    Console.WriteLine($"{names[i]} ns/op={ticks[i] * (1e9 / Stopwatch.Frequency) / count:F1} bytes/op={(double)bytes[i] / count:F1}");
Console.WriteLine($"checksum={sum}");

using Oracle.ManagedDataAccess.Client;

if (args.Length != 3 || !int.TryParse(args[0], out var port)) {
    Console.Error.WriteLine("usage: odpprobe <port> <user> <password>");
    return 2;
}

var dataSource = $"(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=127.0.0.1)(PORT={port}))(CONNECT_DATA=(SERVICE_NAME=TRIXDB)))";
using var conn = new OracleConnection($"User Id={args[1]};Password={args[2]};Data Source={dataSource};Pooling=false;");
conn.Open();
Console.WriteLine("CONNECTED");

using (var cmd = conn.CreateCommand()) {
    cmd.CommandText = "SELECT 1 FROM DUAL";
    var one = Convert.ToInt32(cmd.ExecuteScalar());
    Console.WriteLine($"SELECT_ONE={one}");
    if (one != 1) return 10;
}
using (var cmd = conn.CreateCommand()) {
    cmd.CommandText = "CREATE TABLE odp_wire (id NUMBER PRIMARY KEY, name VARCHAR2(100))";
    cmd.ExecuteNonQuery();
}
using (var cmd = conn.CreateCommand()) {
    cmd.CommandText = "INSERT INTO odp_wire VALUES (:1, :2)";
    cmd.Parameters.Add(new OracleParameter("1", 7));
    cmd.Parameters.Add(new OracleParameter("2", "dotnet"));
    var inserted = cmd.ExecuteNonQuery();
    Console.WriteLine($"INSERTED={inserted}");
    if (inserted != 1) return 11;
}
conn.Commit();
using (var cmd = conn.CreateCommand()) {
    cmd.CommandText = "SELECT name FROM odp_wire WHERE id = :1";
    cmd.Parameters.Add(new OracleParameter("1", 7));
    var name = cmd.ExecuteScalar()?.ToString();
    Console.WriteLine($"NAME={name}");
    if (name != "dotnet") return 12;
}
conn.Close();
Console.WriteLine("ODP_OK");
return 0;

# TrixDB ADO.NET

Requires .NET 10. The package includes native libraries for Windows x86/x64
and Linux x64/ARM64.

```csharp
using TrixDB;

using var source = TrixDbDataSource.Create("Data Source=orders;Mode=Memory;Dialect=MySql");
using var connection = source.OpenConnection();
using var command = connection.CreateCommand();
command.CommandText = "SELECT 1";
Console.WriteLine(command.ExecuteScalar());
```

Keep the data source alive while using a named memory database. Memory data
is volatile. For persistence, use `Mode=File` and a database path as the
data source. Choose `Dialect=Oracle` for Oracle SQL.

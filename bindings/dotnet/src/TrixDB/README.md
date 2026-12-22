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

A file's pages are kept in memory up to 256 MB. `Page Cache Bytes=1073741824`
changes that where more of the data is read again and again, or where memory is
scarce. Every connection to an open file names the same size.

The ADO.NET package is marked AOT-compatible. To publish a NativeAOT
application, set `PublishAot` to `true` and publish for a supported RID.
The native library is included as a NuGet runtime asset and must remain
available beside the published application. NativeAOT requires the platform
linker and compiler toolchain. The separate EF Core provider is outside this
package's AOT support.

The repository's `samples/NativeAotSmoke` exercises prepared commands,
transactions, errors and file reopening using the packaged provider.

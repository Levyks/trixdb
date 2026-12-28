# .NET

TrixDB runs inside your process, with an ADO.NET provider and one for Entity Framework Core. It can also listen like a MySQL or an Oracle server from inside your test, so that code which uses ODP.NET or MySqlConnector doesn't change.

It needs .NET 10, on Windows (x64, x86) or on Linux with glibc (x64, arm64). The native library is in the package. There is none for macOS yet.

```powershell
dotnet add package TrixDB
```

## ADO.NET

```csharp
using TrixDB;

using var source = TrixDbDataSource.Create("Data Source=shop;Mode=Memory;Dialect=MySql");
using var connection = source.OpenConnection();
using var command = connection.CreateCommand();

command.CommandText = "CREATE TABLE products (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(40))";
command.ExecuteNonQuery();

command.CommandText = "INSERT INTO products (name) VALUES (?)";
command.Parameters.Add(new TrixDbParameter { ParameterName = "name", Value = "Tea" });
command.ExecuteNonQuery();

command.Parameters.Clear();
command.CommandText = "SELECT id, name FROM products";
using var reader = command.ExecuteReader();
while (reader.Read()) Console.WriteLine($"{reader.GetInt32(0)} {reader.GetString(1)}");
```

- Placeholders are those of the dialect: `?` for MySQL and `:name` for Oracle. The `@name` of SQL Server doesn't work.
- `Mode=File` keeps the data on disk, with the path in `Data Source`.
- A database in memory lives as long as its data source, so keep that open.

## Entity Framework Core

```powershell
dotnet add package TrixDB.EntityFrameworkCore
```

```csharp
using Microsoft.EntityFrameworkCore;
using TrixDB;
using TrixDB.EntityFrameworkCore;

using var source = TrixDbDataSource.Create("Data Source=library;Mode=Memory;Dialect=MySql");
var options = new DbContextOptionsBuilder<Library>().UseTrixDB(source, TrixDbDialect.MySql).Options;

using (var library = new Library(options))
{
    library.Database.EnsureCreated();
    library.Books.Add(new Book { Title = "The Hour of the Star", Year = 1977 });
    library.SaveChanges();
}
using (var library = new Library(options))
{
    foreach (var book in library.Books.Where(b => b.Year > 1900).OrderBy(b => b.Title))
        Console.WriteLine($"{book.Id} {book.Title}");
}

class Library(DbContextOptions<Library> options) : DbContext(options)
{
    public DbSet<Book> Books => Set<Book>();
}

class Book
{
    public int Id { get; set; }
    public required string Title { get; set; }
    public int Year { get; set; }
}
```

This is for EF Core 10. For Oracle's SQL use `TrixDbDialect.Oracle` with a data source of `Dialect=Oracle`. Queries, includes, paging, change tracking, concurrency tokens and migrations are tested in both dialects. Idempotent migration scripts aren't supported, and compiled and split queries haven't been tested.

## Tests that keep their driver

Your application uses ODP.NET or MySqlConnector, and Testcontainers starts the server. This starts one in the same process instead:

```csharp
using MySqlConnector;
using Oracle.ManagedDataAccess.Client;
using TrixDB;

using var source = TrixDbDataSource.Create("Data Source=orders;Mode=Memory;Dialect=MySql");
source.EnsureBootstrapAdmin("APP", "test");
using var mysql = source.ServeMySql();
using var oracle = source.ServeOracle();

// What your application does, with its own drivers.
using (var connection = new MySqlConnection(
    $"Server=127.0.0.1;Port={mysql.Port};Database=app;User ID=APP;Password=test;SslMode=None"))
{
    connection.Open();
    using var command = connection.CreateCommand();
    command.CommandText = "CREATE TABLE orders (id INT PRIMARY KEY)";
    command.ExecuteNonQuery();
    command.CommandText = "INSERT INTO orders VALUES (42)";
    command.ExecuteNonQuery();
}
using (var connection = new OracleConnection(
    $"User Id=APP;Password=test;Data Source=//127.0.0.1:{oracle.Port}/TRIXDB"))
{
    connection.Open();
    using var command = connection.CreateCommand();
    command.CommandText = "SELECT id FROM orders WHERE ROWNUM = 1";
    Console.WriteLine($"ODP.NET reads what MySqlConnector wrote: {command.ExecuteScalar()}");
}
```

`Database=app` is the schema of the user `APP`, which is where Oracle's client looks. Start only the one you need. In an ASP.NET Core test, put its connection string into the configuration of your `WebApplicationFactory`, as you do with a container. This way EF Core with the provider of Oracle or MySQL can stay as it is, too.

## A copy for every test

```csharp
using TrixDB;

using var migrated = TrixDbDataSource.Create("Data Source=migrated;Mode=Memory;Dialect=MySql");
Run(migrated, "CREATE TABLE users (id INT PRIMARY KEY)");
Run(migrated, "INSERT INTO users VALUES (1), (2)");
using var template = migrated.CaptureTemplate();

for (var test = 1; test <= 3; test++)
{
    using var copy = template.Fork();
    Console.WriteLine($"Test {test} deletes {Run(copy, "DELETE FROM users")} users");
}

static int Run(TrixDbDataSource source, string sql)
{
    using var connection = source.OpenConnection();
    using var command = connection.CreateCommand();
    command.CommandText = sql;
    return command.ExecuteNonQuery();
}
```

`Fork` returns a data source. Pass it to `UseTrixDB` for EF Core, or call `ServeOracle` on it for ODP.NET.

## Native AOT

The ADO.NET provider works with `PublishAot`. The one for EF Core doesn't.

## What is missing

`DbDataAdapter` and `DbCommandBuilder`, and several statements in one command. On Windows the native library needs the [Microsoft Visual C++ runtime](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist), which most computers have.

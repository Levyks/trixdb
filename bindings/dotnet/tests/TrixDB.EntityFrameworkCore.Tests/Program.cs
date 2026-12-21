using Microsoft.EntityFrameworkCore;
using TrixDB;
using Microsoft.EntityFrameworkCore.Infrastructure;
using Microsoft.EntityFrameworkCore.Migrations;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.EntityFrameworkCore.Scaffolding;
using Microsoft.EntityFrameworkCore.Scaffolding.Metadata;
using TrixDB.EntityFrameworkCore;

static void Check(bool condition, string message)
{
    if (!condition) throw new Exception(message);
}

if (args.Length == 4 && args[0] == "--hold-file")
{
    using var source = TrixDbDataSource.Create($"Data Source={args[1]};Mode=File;Dialect=MySql");
    File.WriteAllText(args[2], "ready");
    var deadline = DateTime.UtcNow.AddSeconds(30);
    while (!File.Exists(args[3]) && DateTime.UtcNow < deadline) Thread.Sleep(50);
    return;
}
if (args.Length == 2 && args[0] == "--try-file")
{
    try
    {
        using var source = TrixDbDataSource.Create($"Data Source={args[1]};Mode=File;Dialect=Oracle");
        throw new Exception("A second process unexpectedly opened the database.");
    }
    catch (TrixDbException) { Console.WriteLine("Exclusive file ownership verified."); }
    return;
}

if (args.Contains("--boolean-projections"))
{
    foreach (var dialect in new[] { TrixDbDialect.MySql, TrixDbDialect.Oracle })
    {
        using var source = TrixDbDataSource.Create($"Data Source=bool_{Guid.NewGuid():N};Mode=Memory;Dialect={dialect}");
        var options = new DbContextOptionsBuilder<BooleanContext>().UseTrixDB(source, dialect).Options;
        using var db = new BooleanContext(options);
        db.Database.EnsureCreated();
        db.Rows.AddRange(new BooleanRow { Optional = true }, new BooleanRow { Optional = false }, new BooleanRow { Optional = null });
        db.SaveChanges();
        Check(db.Rows.Any(), "any true");
        int minimum = 100;
        Check(!db.Rows.Any(x => x.Id > minimum), "parameterized any false");
        minimum = 0;
        Check(db.Rows.Any(x => x.Id > minimum), "parameterized any true");
        var optional = db.Rows.OrderBy(x => x.Id).Select(x => x.Optional).ToArray();
        Check(optional.SequenceEqual(new bool?[] { true, false, null }), "nullable boolean columns");
        var negated = db.Rows.OrderBy(x => x.Id).Select(x => !x.Optional).ToArray();
        Check(negated.SequenceEqual(new bool?[] { false, true, null }), "nullable boolean negation");
        var present = db.Rows.OrderBy(x => x.Id).Select(x => x.Optional.HasValue).ToArray();
        Check(present.SequenceEqual(new[] { true, true, false }), "null predicate");
        var predicates = db.Rows.OrderBy(x => x.Id).Select(x => x.Id > minimum + 1).ToArray();
        Check(predicates.SequenceEqual(new[] { false, true, true }), "parameterized boolean projection");
        var numeric = db.Rows.OrderBy(x => x.Id).Select(x => x.Id + 10).ToArray();
        Check(numeric.SequenceEqual(new[] { 11, 12, 13 }), "numeric projection");
        Console.WriteLine($"{dialect}: boolean projections passed");
    }
    return;
}

if (args.Contains("--metadata"))
{
    foreach (var dialect in new[] { TrixDbDialect.MySql, TrixDbDialect.Oracle })
    {
        using var source = TrixDbDataSource.Create($"Data Source=metadata_{Guid.NewGuid():N};Mode=Memory;Dialect={dialect}");
        var options = new DbContextOptionsBuilder<CompositeContext>().UseTrixDB(source, dialect).Options;
        using var db = new CompositeContext(options);
        db.Database.EnsureCreated();
        using var connection = source.OpenConnection();
        var model = new TrixDbDatabaseModelFactory().Create(connection, new DatabaseModelFactoryOptions());
        var parent = model.Tables.Single(t => string.Equals(t.Name, "parents", StringComparison.OrdinalIgnoreCase));
        var child = model.Tables.Single(t => string.Equals(t.Name, "children", StringComparison.OrdinalIgnoreCase));
        Check(parent.PrimaryKey!.Columns.Select(c => c.Name).Select(n => n.ToUpperInvariant()).SequenceEqual(["SECOND", "FIRST"]), "composite primary key order");
        Check(child.ForeignKeys.Single().Columns.Select(c => c.Name).Select(n => n.ToUpperInvariant()).SequenceEqual(["PARENTSECOND", "PARENTFIRST"]), "composite foreign key order");
        Check(child.Indexes.Any(i => i.Columns.Select(c => c.Name).Select(n => n.ToUpperInvariant()).SequenceEqual(["PARENTSECOND", "PARENTFIRST"])), "composite index order");
        Console.WriteLine($"{dialect}: catalog order checks passed");
    }
    return;
}

if (args.Contains("--migrations"))
{
    foreach (var dialect in new[] { TrixDbDialect.MySql, TrixDbDialect.Oracle })
    {
        using var source = TrixDbDataSource.Create($"Data Source=migration_{Guid.NewGuid():N};Mode=Memory;Dialect={dialect}");
        var options = new DbContextOptionsBuilder<MigrationContext>().UseTrixDB(source, dialect)
            .ConfigureWarnings(w => w.Ignore(RelationalEventId.PendingModelChangesWarning)).Options;
        using (var db = new MigrationContext(options))
        {
            TestMigration.Fail = true;
            try { db.Database.Migrate(); throw new Exception("expected migration failure"); }
            catch (InvalidOperationException e) when (e.Message == "test failure") { }
            finally { TestMigration.Fail = false; }
        }
        using var start = new Barrier(2);
        var tasks = Enumerable.Range(0, 2).Select(_ => Task.Run(() =>
        {
            using var db = new MigrationContext(options);
            start.SignalAndWait();
            db.Database.Migrate();
        })).ToArray();
        Task.WaitAll(tasks);
        using (var db = new MigrationContext(options))
        {
            var script = db.GetService<IMigrator>().GenerateScript();
            Check(script.Contains("migration_items"), "migration script");
            Check(db.Database.GetAppliedMigrations().Count() == 1, "one migration history row");
            using var connection = source.OpenConnection();
            using var command = connection.CreateCommand();
            command.CommandText = dialect == TrixDbDialect.MySql ? "SELECT COUNT(*) FROM `migration_items`" : "SELECT COUNT(*) FROM \"migration_items\"";
            Check(Convert.ToInt64(command.ExecuteScalar()) == 1, "migration seed once");
            db.GetService<IMigrator>().Migrate("0");
            Check(!db.Database.GetAppliedMigrations().Any(), "rollback history");
        }
        Console.WriteLine($"{dialect}: migration checks passed");
    }
    return;
}

if (args.Contains("--offline"))
{
    foreach (var dialect in new[] { TrixDbDialect.MySql, TrixDbDialect.Oracle, TrixDbDialect.MySql })
    {
        var options = new DbContextOptionsBuilder<OrdersContext>()
            .UseTrixDB($"Data Source=offline;Mode=Memory;Dialect={dialect}").Options;
        using var db = new OrdersContext(options);
        int min = 3;
        var sql = db.Orders.Where(o => o.Id > min && o.Name.StartsWith("A"))
            .OrderBy(o => o.Id).Skip(1).Take(2).ToQueryString();
        Check(sql.Contains(dialect == TrixDbDialect.MySql ? "LIMIT" : "FETCH NEXT"), "pagination dialect");
        Check(sql.Contains(dialect == TrixDbDialect.MySql ? "`orders`" : "\"orders\""), "identifier dialect");
        var ddl = db.Database.GenerateCreateScript();
        Check(ddl.Contains(dialect == TrixDbDialect.MySql ? "AUTO_INCREMENT" : "IDENTITY"), "identity DDL");
        Console.WriteLine($"{dialect} SQL: {sql}\n{ddl}");
    }
    return;
}
foreach (var dialect in new[] { TrixDbDialect.MySql, TrixDbDialect.Oracle })
{
    using var source = TrixDbDataSource.Create($"Data Source=ef_{dialect}_{Guid.NewGuid():N};Mode=Memory;Dialect={dialect}");
    var options = new DbContextOptionsBuilder<OrdersContext>().UseTrixDB(source, dialect).Options;
    using (var db = new OrdersContext(options))
    {
        Check(db.Database.EnsureCreated(), "schema creation");
        var order = new Order { Name = "first", Version = 1 };
        db.Orders.Add(order);
        Check(db.SaveChanges() == 1 && order.Id > 0, "generated identity");
        db.Lines.Add(new Line { OrderId = order.Id, Text = "line" });
        Check(await db.SaveChangesAsync() == 1, "dependent insert");
        using (var connection = source.OpenConnection())
        using (var command = connection.CreateCommand())
        {
            command.CommandText = dialect == TrixDbDialect.MySql ? "SELECT `Name` FROM `orders`" : "SELECT \"Name\" FROM \"orders\"";
            Check((string?)command.ExecuteScalar() == "first", "ADO reads EF insert");
            command.CommandText = dialect == TrixDbDialect.MySql
                ? "UPDATE `orders` SET `Name` = 'via ado'"
                : "UPDATE \"orders\" SET \"Name\" = 'via ado'";
            Check(command.ExecuteNonQuery() == 1, "ADO update");
            db.ChangeTracker.Clear();
            Check(db.Orders.Single().Name == "via ado", "EF reads ADO update");
            command.CommandText = dialect == TrixDbDialect.MySql
                ? "UPDATE `orders` SET `Name` = 'first'"
                : "UPDATE \"orders\" SET \"Name\" = 'first'";
            Check(command.ExecuteNonQuery() == 1, "ADO restore");
        }
        db.ChangeTracker.Clear();
        var min = 0;
        var max = 100;
        string? name = "first";
        var repeated = db.Orders.Where(o => o.Id > min && o.Id < max && o.Id > min
            && (name == null || o.Name == name) && o.Lines.Any(l => l.OrderId > min)).ToList();
        Check(repeated.Count == 1, "repeated and distinct parameters in subquery");
        name = null;
        Check(db.Orders.Where(o => name == null || o.Name == name).Count() == 1, "nullable parameter");
        var page = db.Orders.Where(o => o.Id > min).OrderBy(o => o.Id).Skip(0).Take(2).ToList();
        Check(page.Count == 1, "pagination");
        var found = db.Orders.Include(o => o.Lines).Where(o => o.Id > min).ToList().Single();
        if (args.Contains("--derived"))
        {
            var pagedInclude = db.Orders.Include(o => o.Lines).OrderBy(o => o.Id).Take(2).ToList();
            Check(pagedInclude.Count == 1, "paginated include");
        }
        Check(found.Name == "first" && found.Lines.Single().Text == "line", "include and pagination");
        found.Name = "updated";
        found.Version++;
        Check(db.SaveChanges() == 1, "update");
    }
    using (var a = new OrdersContext(options))
    using (var b = new OrdersContext(options))
    {
        var first = a.Orders.Single();
        var stale = b.Orders.Single();
        first.Version++;
        a.SaveChanges();
        stale.Name = "stale";
        try { b.SaveChanges(); throw new Exception("missing concurrency failure"); }
        catch (DbUpdateConcurrencyException) { }
    }
    Console.WriteLine($"{dialect}: EF application checks passed");
}

public class OrdersContext(DbContextOptions<OrdersContext> options) : DbContext(options)
{
    public DbSet<Order> Orders => Set<Order>();
    public DbSet<Line> Lines => Set<Line>();
    protected override void OnModelCreating(ModelBuilder model)
    {
        model.Entity<Order>().ToTable("orders");
        model.Entity<Order>().Property(o => o.Version).IsConcurrencyToken();
        model.Entity<Line>().ToTable("lines");
        model.Entity<Line>().HasOne(l => l.Order).WithMany(o => o.Lines).HasForeignKey(l => l.OrderId);
    }
}
public class Order
{
    public int Id { get; set; }
    public string Name { get; set; } = "";
    public int Version { get; set; }
    public List<Line> Lines { get; set; } = [];
}
public class Line
{
    public int Id { get; set; }
    public int OrderId { get; set; }
    public string Text { get; set; } = "";
    public Order? Order { get; set; }
}






public class MigrationContext(DbContextOptions<MigrationContext> options) : DbContext(options) { }

[DbContext(typeof(MigrationContext))]
[Migration("20260101000000_Initial")]
public class TestMigration : Migration
{
    public static bool Fail;
    protected override void Up(MigrationBuilder migration)
    {
        if (Fail) throw new InvalidOperationException("test failure");
        migration.CreateTable("migration_items", columns: table => new { Id = table.Column<int>(nullable: false) },
            constraints: table => table.PrimaryKey("PK_migration_items", x => x.Id));
        migration.InsertData(table: "migration_items", columns: ["Id"], columnTypes: ["INTEGER"], values: [7]);
    }
    protected override void Down(MigrationBuilder migration) => migration.DropTable("migration_items");
}

public class CompositeContext(DbContextOptions<CompositeContext> options) : DbContext(options)
{
    protected override void OnModelCreating(ModelBuilder model)
    {
        model.Entity<CompositeParent>().ToTable("parents").HasKey(x => new { x.Second, x.First });
        model.Entity<CompositeChild>().ToTable("children").HasKey(x => x.Id);
        model.Entity<CompositeChild>().HasOne<CompositeParent>().WithMany()
            .HasForeignKey(x => new { x.ParentSecond, x.ParentFirst });
        model.Entity<CompositeChild>().HasIndex(x => new { x.ParentSecond, x.ParentFirst });
    }
}
public class CompositeParent { public int First { get; set; } public int Second { get; set; } }
public class CompositeChild { public int Id { get; set; } public int ParentFirst { get; set; } public int ParentSecond { get; set; } }

public class BooleanRow
{
    public int Id { get; set; }
    public bool? Optional { get; set; }
}
public class BooleanContext(DbContextOptions<BooleanContext> options) : DbContext(options)
{
    public DbSet<BooleanRow> Rows => Set<BooleanRow>();
}

using Microsoft.EntityFrameworkCore;
using TrixDB;
using TrixDB.EntityFrameworkCore;

static void Check(bool condition, string message)
{
    if (!condition) throw new Exception(message);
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
        Check(db.SaveChanges() == 1, "dependent insert");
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






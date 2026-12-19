using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Design;
using TrixDB.EntityFrameworkCore;

public class ToolContext(DbContextOptions<ToolContext> options) : DbContext(options)
{
    public DbSet<ToolItem> Items => Set<ToolItem>();
    protected override void OnModelCreating(ModelBuilder model) => model.Entity<ToolItem>().ToTable("tool_items");
}

public class ToolItem
{
    public int Id { get; set; }
    public string Name { get; set; } = "";
}

public class ToolContextFactory : IDesignTimeDbContextFactory<ToolContext>
{
    public ToolContext CreateDbContext(string[] args)
    {
        var connectionString = Environment.GetEnvironmentVariable("TRIXDB_EF_TOOL_CONNECTION")
            ?? throw new InvalidOperationException("Set TRIXDB_EF_TOOL_CONNECTION to a disposable database.");
        var options = new DbContextOptionsBuilder<ToolContext>().UseTrixDB(connectionString).Options;
        return new ToolContext(options);
    }
}

public static class Program
{
    public static void Main() { }
}

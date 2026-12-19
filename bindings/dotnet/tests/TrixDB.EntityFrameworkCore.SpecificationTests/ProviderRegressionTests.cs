using TrixDB;
using TrixDB.EntityFrameworkCore;

namespace TrixDB.SpecificationTests;

public class ProviderRegressionTests
{
    [Theory]
    [InlineData(TrixDbDialect.MySql)]
    [InlineData(TrixDbDialect.Oracle)]
    public async Task Structural_json_scalar_queries_and_generated_keys(TrixDbDialect dialect)
    {
        await using var source = TrixDbDataSource.Create($"Data Source=regression_{Guid.NewGuid():N};Mode=Memory;Dialect={dialect}");
        var options = new DbContextOptionsBuilder<RegressionContext>().UseTrixDB(source, dialect).Options;
        await using var context = new RegressionContext(options);
        await context.Database.EnsureCreatedAsync();
        var row = new JsonRow { Document = new Document { Score = 7, Name = "hello" } };
        var empty = new GeneratedOnly();
        context.Add(row);
        context.Add(empty);
        await context.SaveChangesAsync();
        Assert.True(row.Id > 0);
        Assert.True(empty.Id > 0);
        Assert.Equal("hello", await context.Set<JsonRow>().Where(x => x.Document.Score > 3)
            .Select(x => x.Document.Name).SingleAsync());
    }

    private sealed class RegressionContext(DbContextOptions<RegressionContext> options) : DbContext(options)
    {
        protected override void OnModelCreating(ModelBuilder builder)
        {
            builder.Entity<GeneratedOnly>();
            builder.Entity<JsonRow>().OwnsOne(x => x.Document, x => x.ToJson());
        }
    }

    private sealed class JsonRow { public int Id { get; set; } public Document Document { get; set; } = new(); }
    private sealed class Document { public int Score { get; set; } public string Name { get; set; } = ""; }
    private sealed class GeneratedOnly { public int Id { get; set; } }
}

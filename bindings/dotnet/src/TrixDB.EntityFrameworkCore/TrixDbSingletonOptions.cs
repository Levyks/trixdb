using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Infrastructure;
using TrixDB;

namespace TrixDB.EntityFrameworkCore;

public sealed class TrixDbSingletonOptions : ISingletonOptions
{
    public TrixDbDialect Dialect { get; private set; }
    public void Initialize(IDbContextOptions options)
        => Dialect = options.FindExtension<TrixDbOptionsExtension>()!.Dialect;
    public void Validate(IDbContextOptions options)
    {
        if (options.FindExtension<TrixDbOptionsExtension>()!.Dialect != Dialect)
            throw new InvalidOperationException("TrixDB dialect changed within an internal service provider.");
    }
}

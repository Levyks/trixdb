using TrixDB.Native;

namespace TrixDB;

public sealed class TrixDbTemplate : IDisposable
{
    private TrixTemplate? template;
    private readonly TrixDbDialect dialect;
    private readonly object gate = new();
    internal TrixDbTemplate(TrixTemplate template, TrixDbDialect dialect)
    { this.template = template; this.dialect = dialect; }
    public TrixDbDataSource Fork()
    {
        lock (gate)
        {
            var current = template ?? throw new ObjectDisposedException(nameof(TrixDbTemplate));
            string name = Guid.NewGuid().ToString("N");
            TrixDatabase database;
            try { database = current.Fork(); }
            catch (TrixErrorException e) { throw TrixDbException.From(e); }
            var lease = DatabaseRegistry.RegisterFork(database, name);
            return new TrixDbDataSource($"Data Source={name};Mode=Memory;Dialect={dialect}", lease);
        }
    }
    public void Dispose()
    {
        lock (gate)
        {
            template?.Release();
            template?.Dispose();
            template = null;
        }
    }
}

using System.Data;
using System.Data.Common;
using TrixDB.Native;

namespace TrixDB;

public sealed class TrixDbTransaction : DbTransaction
{
    private TrixDbConnection? connection;
    private bool disposed;
    private readonly IsolationLevel isolation;
    internal TrixDbTransaction(TrixDbConnection connection, IsolationLevel isolation)
    { this.connection = connection; this.isolation = isolation; }
    protected override DbConnection? DbConnection => connection;
    public override IsolationLevel IsolationLevel => isolation;
    internal void Invalidate() => connection = null;
    private void Finish(bool commit)
    {
        ObjectDisposedException.ThrowIf(disposed, this);
        var c = connection ?? throw new InvalidOperationException("Transaction has completed.");
        var session = c.RequireSession();
        try
        {
            if (commit) session.Commit(); else session.Rollback();
            session.SetAutocommit(true);
        }
        catch (TrixErrorException e)
        {
            Invalidate();
            c.Transaction = null;
            try { c.Close(); } catch { }
            throw TrixDbException.From(e);
        }
        Invalidate();
        c.Transaction = null;
    }
    public override void Commit() => Finish(true);
    public override void Rollback() => Finish(false);
    public override bool SupportsSavepoints => true;
    public override void Save(string savepointName) => Invoke(s => s.Savepoint(savepointName));
    public override void Rollback(string savepointName) => Invoke(s => s.RollbackToSavepoint(savepointName));
    public override void Release(string savepointName) => Invoke(s => s.ReleaseSavepoint(savepointName));
    private void Invoke(Action<TrixSession> action)
    {
        var c = connection ?? throw new InvalidOperationException("Transaction has completed.");
        try { action(c.RequireSession()); } catch (TrixErrorException e) { throw TrixDbException.From(e); }
    }
    protected override void Dispose(bool disposing)
    {
        if (disposing && !disposed)
        {
            if (connection is not null) Rollback();
            disposed = true;
        }
        base.Dispose(disposing);
    }
}

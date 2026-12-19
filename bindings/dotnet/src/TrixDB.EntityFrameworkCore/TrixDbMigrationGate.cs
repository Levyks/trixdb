using System.Runtime.CompilerServices;
using Microsoft.EntityFrameworkCore.Migrations;
using Microsoft.EntityFrameworkCore.Storage;
using TrixDB;

namespace TrixDB.EntityFrameworkCore;

// The ADO owner identifies the native database across connections and dialects.
// File ownership is exclusive in redb, while memory owners are process-local.
internal static class TrixDbMigrationGate
{
    private static readonly ConditionalWeakTable<object, SemaphoreSlim> Gates = new();
    internal static async Task<IMigrationsDatabaseLock> Enter(IHistoryRepository history, IRelationalConnection connection,
        bool asynchronous, CancellationToken cancellationToken)
    {
        if (asynchronous) await connection.OpenAsync(cancellationToken).ConfigureAwait(false);
        else connection.Open();
        try
        {
            var owner = ((TrixDbConnection)connection.DbConnection).DatabaseIdentity;
            var semaphore = Gates.GetValue(owner, _ => new SemaphoreSlim(1));
            bool entered = asynchronous
                ? await semaphore.WaitAsync(TimeSpan.FromSeconds(30), cancellationToken).ConfigureAwait(false)
                : semaphore.Wait(TimeSpan.FromSeconds(30), cancellationToken);
            if (!entered) throw new TimeoutException("Timed out waiting for the TrixDB migration lock.");
            return new TrixDbMigrationLock(history, connection, semaphore);
        }
        catch
        {
            if (asynchronous) await connection.CloseAsync().ConfigureAwait(false);
            else connection.Close();
            throw;
        }
    }
}

internal sealed class TrixDbMigrationLock(IHistoryRepository history, IRelationalConnection connection, SemaphoreSlim semaphore)
    : IDisposable, IMigrationsDatabaseLock
{
    private int disposed;
    public void Dispose()
    {
        if (Interlocked.Exchange(ref disposed, 1) != 0) return;
        try { connection.Close(); }
        finally { semaphore.Release(); }
    }
    public async ValueTask DisposeAsync()
    {
        if (Interlocked.Exchange(ref disposed, 1) != 0) return;
        try { await connection.CloseAsync().ConfigureAwait(false); }
        finally { semaphore.Release(); }
    }
    public IHistoryRepository HistoryRepository => history;
}

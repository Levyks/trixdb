using System.Net;
using TrixDB.Native;

namespace TrixDB;

/// <summary>
/// A network listener on the database of a data source. Clients connect to it with the
/// drivers of MySQL or Oracle. Disposing it, or its data source, stops it.
/// </summary>
public sealed class TrixDbServer : IDisposable
{
    private readonly TrixDbDataSource owner;
    private readonly object gate = new();
    private TrixListener? listener;

    internal TrixDbServer(TrixDbDataSource owner, TrixListener listener)
    {
        this.owner = owner;
        EndPoint = IPEndPoint.Parse(listener.LocalAddress());
        this.listener = listener;
    }

    /// <summary>The bound address, with the port that was chosen when none was asked for.</summary>
    public IPEndPoint EndPoint { get; }

    public int Port => EndPoint.Port;

    /// <summary>
    /// Stops accepting clients and gives the connected ones time to finish, up to 30 seconds.
    /// Fails when statements still run after it.
    /// </summary>
    public void Shutdown(TimeSpan grace)
    {
        if (grace < TimeSpan.Zero || grace > TimeSpan.FromSeconds(30))
            throw new ArgumentOutOfRangeException(nameof(grace), "The grace period is between zero and 30 seconds.");
        lock (gate)
        {
            if (Take() is not { } running) return;
            try { running.CloseChecked((ulong)grace.TotalMilliseconds); }
            catch (TrixErrorException e) { throw TrixDbException.From(e); }
            finally { running.Dispose(); }
        }
    }

    /// <summary>Stops at once and closes the connections of its clients.</summary>
    public void Dispose()
    {
        lock (gate) Take()?.Dispose();
    }

    private TrixListener? Take()
    {
        var running = listener;
        listener = null;
        if (running is not null) owner.Forget(this);
        return running;
    }
}

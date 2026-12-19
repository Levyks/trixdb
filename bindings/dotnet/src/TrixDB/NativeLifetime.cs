namespace TrixDB.Native;

// BoltFFI 0.32.1 passes raw handles. Leases keep wrappers alive and defer native
// destruction until all calls using a handle have returned.
internal sealed class NativeLifetime
{
    private readonly object gate = new();
    private int active;
    private bool closing, closed;
    internal NativeLease Acquire(object owner)
    {
        lock (gate)
        {
            if (closing) throw new ObjectDisposedException(owner.GetType().Name);
            active++;
            return new NativeLease(this, owner);
        }
    }
    internal void Release()
    {
        lock (gate) { if (--active == 0) Monitor.PulseAll(gate); }
    }
    internal void Close(Action release)
    {
        lock (gate)
        {
            if (closing)
            {
                while (!closed) Monitor.Wait(gate);
                return;
            }
            closing = true;
            while (active != 0) Monitor.Wait(gate);
            try { release(); }
            finally { closed = true; Monitor.PulseAll(gate); }
        }
    }
}

internal sealed class NativeLease(NativeLifetime lifetime, object owner) : IDisposable
{
    private NativeLifetime? current = lifetime;
    public void Dispose()
    {
        Interlocked.Exchange(ref current, null)?.Release();
        GC.KeepAlive(owner);
    }
}

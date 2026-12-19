using System.Diagnostics.CodeAnalysis;
using System.Data;
using System.Data.Common;
using TrixDB.Native;

namespace TrixDB;

public sealed class TrixDbCommand : DbCommand
{
    private string text = "";
    private TrixDbConnection? connection;
    private TrixDbTransaction? transaction;
    private TrixPrepared? prepared;
    private TrixSession? preparedSession;
    private StatementDescription description;
    private readonly TrixDbParameterCollection parameters = new();
    private readonly object cancelGate = new();
    private TrixCancelToken? active;
    private TrixCancelToken? spareToken;
    private bool activeCancelled, disposed;
    private int timeout;
    private CommandType type = CommandType.Text;
    [AllowNull]
    public override string CommandText
    {
        get => text;
        set { if (text != value) { EnsureIdle(); ClearPrepared(); text = value ?? ""; } }
    }
    public override int CommandTimeout
    {
        get => timeout;
        set { ArgumentOutOfRangeException.ThrowIfNegative(value); timeout = value; }
    }
    public override CommandType CommandType
    {
        get => type;
        set { if (value != CommandType.Text) throw new NotSupportedException("Only SQL text is supported."); type = value; }
    }
    public override bool DesignTimeVisible { get; set; } = true;
    public override UpdateRowSource UpdatedRowSource { get; set; } = UpdateRowSource.None;
    protected override DbConnection? DbConnection
    {
        get => connection;
        set
        {
            if (value is not null and not TrixDbConnection) throw new ArgumentException("Expected TrixDbConnection.");
            if (connection != value) { EnsureIdle(); ClearPrepared(); connection = (TrixDbConnection?)value; transaction = null; }
        }
    }
    protected override DbTransaction? DbTransaction
    {
        get => transaction;
        set
        {
            if (value is not null and not TrixDbTransaction) throw new ArgumentException("Expected TrixDbTransaction.");
            transaction = (TrixDbTransaction?)value;
        }
    }
    protected override DbParameterCollection DbParameterCollection => parameters;
    protected override DbParameter CreateDbParameter() => new TrixDbParameter();
    public string[]? GeneratedKeyColumns { get; set; }
    public IReadOnlyList<object?[]> GeneratedKeys { get; private set; } = Array.Empty<object?[]>();
    private void ClearPrepared() { prepared?.Dispose(); prepared = null; preparedSession = null; }
    private void EnsureIdle()
    {
        lock (cancelGate) if (active is not null) throw new InvalidOperationException("Command has an active execution or reader.");
    }
    private TrixSession Session()
    {
        var c = connection ?? throw new InvalidOperationException("Connection is required.");
        if (transaction is not null && c.Transaction != transaction)
            throw new InvalidOperationException("Transaction is no longer active.");
        if (c.Transaction is not null && transaction != c.Transaction)
            throw new InvalidOperationException("Assign the active transaction to the command.");
        return c.RequireSession();
    }
    public override void Prepare()
    {
        var session = Session();
        if (string.IsNullOrWhiteSpace(text)) throw new InvalidOperationException("CommandText is required.");
        if (prepared is not null && ReferenceEquals(preparedSession, session)) return;
        ClearPrepared();
        try
        {
            prepared = session.Prepare(text);
            preparedSession = session;
            description = prepared.Describe();
        }
        catch (TrixErrorException e) { ClearPrepared(); throw TrixDbException.From(e); }
    }
    private FfiParam[] Bind(IReadOnlyList<object?>? values = null)
    {
        var layout = description.Parameters;
        if (parameters.Count != layout.Length) throw new ArgumentException("Parameter count does not match the statement.");
        if (values is not null && values.Count != parameters.Count) throw new ArgumentException("Batch row parameter count mismatch.");
        var result = new FfiParam[layout.Length];
        for (int i = 0; i < layout.Length; i++)
        {
            var meta = layout[i];
            int index = meta.Kind switch
            {
                BindKindTag.Named => parameters.IndexOf(meta.Name ?? ""),
                BindKindTag.Numbered => checked((int)(meta.NumberedPosition ?? 0) - 1),
                _ => i
            };
            if (index < 0 || index >= parameters.Count) throw new ArgumentException($"Missing parameter {meta.Name ?? i.ToString()}.");
            var parameter = (TrixDbParameter)parameters[index];
            if (values is null) result[i] = Values.Encode(parameter);
            else
            {
                var rowParameter = new TrixDbParameter(parameter.ParameterName, values[index] ?? DBNull.Value);
                if (parameter.HasExplicitDbType) rowParameter.DbType = parameter.DbType;
                result[i] = Values.Encode(rowParameter);
            }
        }
        return result;
    }
    private static readonly KeyRequest IdentityKeys = new KeyRequest.Identity();
    private KeyRequest Keys() => GeneratedKeyColumns is { Length: > 0 } names
        ? new KeyRequest.Named(names) : IdentityKeys;
    internal sealed class ExecutionScope : IDisposable
    {
        private readonly TrixDbCommand command;
        private readonly CancellationToken cancellation;
        private readonly CancellationTokenRegistration registration;
        private readonly Timer? timer;
        private int timedOut, disposed;
        internal TrixCancelToken Token { get; }
        internal ExecutionScope(TrixDbCommand command, CancellationToken cancellation)
        {
            this.command = command;
            this.cancellation = cancellation;
            cancellation.ThrowIfCancellationRequested();
            lock (command.cancelGate)
            {
                ObjectDisposedException.ThrowIf(command.disposed, command);
                if (command.active is not null) throw new InvalidOperationException("Command is already executing.");
                Token = command.spareToken ?? TrixNative.NewCancelToken();
                command.spareToken = null;
                command.activeCancelled = false;
                command.active = Token;
            }
            registration = cancellation.Register(Cancel);
            if (command.timeout > 0)
                timer = new Timer(_ => { Interlocked.Exchange(ref timedOut, 1); Cancel(); }, null,
                    TimeSpan.FromSeconds(command.timeout), Timeout.InfiniteTimeSpan);
        }
        internal void Cancel()
        {
            lock (command.cancelGate) if (Volatile.Read(ref disposed) == 0 && ReferenceEquals(command.active, Token))
            { command.activeCancelled = true; Token.Cancel(); }
        }
        internal Exception Map(TrixErrorException e)
        {
            if (cancellation.IsCancellationRequested) return new OperationCanceledException(cancellation);
            if (Volatile.Read(ref timedOut) != 0) return new TimeoutException("TrixDB command timed out.", e);
            return TrixDbException.From(e);
        }
        public void Dispose()
        {
            if (Interlocked.Exchange(ref disposed, 1) != 0) return;
            lock (command.cancelGate)
            {
                if (ReferenceEquals(command.active, Token))
                {
                    command.active = null;
                    if (!command.activeCancelled && !command.disposed) command.spareToken = Token;
                    else Token.Dispose();
                }
            }
            timer?.Dispose();
            registration.Dispose();
        }
    }
    private (TrixExecution Execution, ExecutionScope Scope) Run(CancellationToken cancellationToken = default)
    {
        var session = Session();
        if (string.IsNullOrWhiteSpace(text)) throw new InvalidOperationException("CommandText is required.");
        if (parameters.Count > 0) Prepare();
        var args = parameters.Count > 0 ? Bind() : Array.Empty<FfiParam>();
        var scope = new ExecutionScope(this, cancellationToken);
        try
        {
            var execution = parameters.Count == 0 ? session.ExecuteWithCancel(scope.Token, text, args, Keys())
                : session.ExecutePreparedWithCancel(scope.Token, prepared!, args, Keys());
            return (execution, scope);
        }
        catch (TrixErrorException e) { var mapped = scope.Map(e); scope.Dispose(); throw mapped; }
        catch { scope.Dispose(); throw; }
    }
    private T WithCancellation<T>(Func<TrixCancelToken, T> action, CancellationToken cancellationToken)
    {
        using var scope = new ExecutionScope(this, cancellationToken);
        try { return action(scope.Token); }
        catch (TrixErrorException e) { throw scope.Map(e); }
    }
    public IReadOnlyList<ulong> ExecuteBatch(IReadOnlyList<IReadOnlyList<object?>> rows, bool atomic = true, uint chunkSize = 256)
    {
        ArgumentNullException.ThrowIfNull(rows);
        ArgumentOutOfRangeException.ThrowIfZero(chunkSize);
        var session = Session();
        Prepare();
        var bound = rows.Select(row => new ParamRow(Bind(row))).ToArray();
        var result = WithCancellation(token => session.ExecuteBatchPreparedWithCancel(token, prepared!, bound,
            atomic, chunkSize, Keys()), default);
        GeneratedKeys = result.Keys.Rows.Select(r => r.Values.Select(Values.Decode).Cast<object?>().ToArray()).ToArray();
        return result.Counts;
    }
    public override void Cancel() { lock (cancelGate) { if (active is not null) { activeCancelled = true; active.Cancel(); } } }
    public override int ExecuteNonQuery() => ExecuteNonQueryCore(default);
    private int ExecuteNonQueryCore(CancellationToken cancellationToken)
    {
        var (execution, scope) = Run(cancellationToken);
        using var scopeOwner = scope;
        using var executionOwner = execution;
        var summary = execution.Summary();
        UpdateReceipt(summary);
        // Only row-producing executions own a cursor that needs to be released.
        if (summary.Kind == OutcomeKind.Rows)
        {
            using var cursor = execution.TakeCursor();
        }
        return summary.Mutation is { } mutation ? checked((int)mutation.Affected) : -1;
    }
    private void UpdateReceipt(ExecutionSummary summary)
    {
        var rows = summary.Mutation?.Keys.Rows;
        GeneratedKeys = rows is { Length: > 0 }
            ? rows.Select(r => r.Values.Select(Values.Decode).Cast<object?>().ToArray()).ToArray()
            : Array.Empty<object?[]>();
    }
    protected override DbDataReader ExecuteDbDataReader(CommandBehavior behavior) => ExecuteReaderCore(behavior, default);
    private DbDataReader ExecuteReaderCore(CommandBehavior behavior, CancellationToken cancellationToken)
    {
        if ((behavior & ~(CommandBehavior.CloseConnection | CommandBehavior.SequentialAccess | CommandBehavior.SingleResult |
                          CommandBehavior.SingleRow | CommandBehavior.SchemaOnly | CommandBehavior.KeyInfo)) != 0)
            throw new NotSupportedException("Unsupported reader behavior.");
        if (behavior.HasFlag(CommandBehavior.SchemaOnly))
        {
            Prepare();
            return new TrixDbDataReader(description.Columns, null, behavior, connection!, -1);
        }
        var (execution, scope) = Run(cancellationToken);
        using var executionOwner = execution;
        try
        {
            var summary = execution.Summary();
            UpdateReceipt(summary);
            var cursor = execution.TakeCursor();
            try { return new TrixDbDataReader(cursor?.Columns() ?? [], cursor, behavior, connection!,
                summary.Mutation is { } m ? checked((int)m.Affected) : -1, scope); }
            catch { cursor?.Dispose(); throw; }
        }
        catch { scope.Dispose(); throw; }
    }
    public override object? ExecuteScalar()
    {
        using var reader = ExecuteReader(CommandBehavior.SingleRow);
        return reader.Read() && reader.FieldCount > 0 ? reader.GetValue(0) : null;
    }
    public override Task<int> ExecuteNonQueryAsync(CancellationToken cancellationToken) =>
        Task.Run(() => ExecuteNonQueryCore(cancellationToken), cancellationToken);
    protected override Task<DbDataReader> ExecuteDbDataReaderAsync(CommandBehavior behavior, CancellationToken cancellationToken) =>
        Task.Run(() => ExecuteReaderCore(behavior, cancellationToken), cancellationToken);
    public override async Task<object?> ExecuteScalarAsync(CancellationToken cancellationToken)
    {
        using var reader = await ExecuteReaderCoreAsync(cancellationToken).ConfigureAwait(false);
        return reader.Read() && reader.FieldCount > 0 ? reader.GetValue(0) : null;
    }
    private Task<DbDataReader> ExecuteReaderCoreAsync(CancellationToken cancellationToken) =>
        ExecuteDbDataReaderAsync(CommandBehavior.SingleRow, cancellationToken);
    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            lock (cancelGate) { disposed = true; spareToken?.Dispose(); spareToken = null; }
            ClearPrepared();
        }
        base.Dispose(disposing);
    }
}

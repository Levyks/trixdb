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
    private int timeout;
    private CommandType type = CommandType.Text;
    [AllowNull]
    public override string CommandText
    {
        get => text;
        set { if (text != value) { ClearPrepared(); text = value ?? ""; } }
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
            if (connection != value) { ClearPrepared(); connection = (TrixDbConnection?)value; transaction = null; }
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
            result[i] = Values.Encode(values is null ? parameter : new TrixDbParameter(parameter.ParameterName, values[index])
                { DbType = parameter.DbType });
        }
        return result;
    }
    private KeyRequest Keys() => GeneratedKeyColumns is { Length: > 0 } names
        ? new KeyRequest.Named(names) : new KeyRequest.Identity();
    private TrixExecution Run(CancellationToken cancellationToken = default)
    {
        var session = Session();
        if (parameters.Count > 0) Prepare();
        var args = parameters.Count > 0 ? Bind() : Array.Empty<FfiParam>();
        return WithCancellation(token => parameters.Count == 0 ? session.ExecuteWithCancel(token, text, args, Keys())
            : session.ExecutePreparedWithCancel(token, prepared!, args, Keys()), cancellationToken);
    }
    private T WithCancellation<T>(Func<TrixCancelToken, T> action, CancellationToken cancellationToken)
    {
        cancellationToken.ThrowIfCancellationRequested();
        var token = TrixNative.NewCancelToken();
        lock (cancelGate)
        {
            if (active is not null) { token.Dispose(); throw new InvalidOperationException("Command is already executing."); }
            active = token;
        }
        using var registration = cancellationToken.Register(() => { lock (cancelGate) { if (ReferenceEquals(active, token)) token.Cancel(); } });
        using var timer = timeout > 0 ? new Timer(_ => { lock (cancelGate) { if (ReferenceEquals(active, token)) token.Cancel(); } }, null, TimeSpan.FromSeconds(timeout), Timeout.InfiniteTimeSpan) : null;
        try { return action(token); }
        catch (TrixErrorException) when (cancellationToken.IsCancellationRequested) { throw new OperationCanceledException(cancellationToken); }
        catch (TrixErrorException e) { throw TrixDbException.From(e); }
        finally
        {
            lock (cancelGate) { active = null; token.Dispose(); }
        }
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
    public override void Cancel() { lock (cancelGate) active?.Cancel(); }
    public override int ExecuteNonQuery() => ExecuteNonQueryCore(default);
    private int ExecuteNonQueryCore(CancellationToken cancellationToken)
    {
        using var execution = Run(cancellationToken);
        var summary = execution.Summary();
        UpdateReceipt(summary);
        using var cursor = execution.TakeCursor();
        return summary.Mutation is { } mutation ? checked((int)mutation.Affected) : -1;
    }
    private void UpdateReceipt(ExecutionSummary summary)
    {
        GeneratedKeys = summary.Mutation?.Keys.Rows.Select(r => r.Values.Select(Values.Decode).Cast<object?>().ToArray()).ToArray()
            ?? Array.Empty<object?[]>();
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
        using var execution = Run(cancellationToken);
        var summary = execution.Summary();
        UpdateReceipt(summary);
        var cursor = execution.TakeCursor();
        try { return new TrixDbDataReader(cursor?.Columns() ?? [], cursor, behavior, connection!,
            summary.Mutation is { } m ? checked((int)m.Affected) : -1); }
        catch { cursor?.Dispose(); throw; }
    }
    public override object? ExecuteScalar()
    {
        using var reader = ExecuteReader(CommandBehavior.SingleRow);
        return reader.Read() && reader.FieldCount > 0 ? reader.GetValue(0) : null;
    }
    public override Task<int> ExecuteNonQueryAsync(CancellationToken cancellationToken) =>
        Task.Run(() => ExecuteNonQueryCore(cancellationToken), CancellationToken.None);
    protected override Task<DbDataReader> ExecuteDbDataReaderAsync(CommandBehavior behavior, CancellationToken cancellationToken) =>
        Task.Run(() => ExecuteReaderCore(behavior, cancellationToken), CancellationToken.None);
    public override async Task<object?> ExecuteScalarAsync(CancellationToken cancellationToken)
    {
        using var reader = await ExecuteReaderCoreAsync(cancellationToken).ConfigureAwait(false);
        return reader.Read() && reader.FieldCount > 0 ? reader.GetValue(0) : null;
    }
    private Task<DbDataReader> ExecuteReaderCoreAsync(CancellationToken cancellationToken) =>
        ExecuteDbDataReaderAsync(CommandBehavior.SingleRow, cancellationToken);
    protected override void Dispose(bool disposing) { if (disposing) ClearPrepared(); base.Dispose(disposing); }
}









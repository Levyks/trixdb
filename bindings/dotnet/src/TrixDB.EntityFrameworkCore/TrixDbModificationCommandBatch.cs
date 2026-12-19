using System.Data;
using System.Text;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Storage;
using Microsoft.EntityFrameworkCore.Update;
using TrixDB;

namespace TrixDB.EntityFrameworkCore;

public sealed class TrixDbModificationCommandBatchFactory(ModificationCommandBatchFactoryDependencies dependencies)
    : IModificationCommandBatchFactory
{
    public ModificationCommandBatch Create() => new TrixDbModificationCommandBatch(dependencies);
}

// A command receipt belongs to exactly one row. Execute each modification independently
// within EF's transaction so generated keys and concurrency checks cannot be misattributed.
public sealed class TrixDbModificationCommandBatch(ModificationCommandBatchFactoryDependencies dependencies)
    : ModificationCommandBatch
{
    private readonly List<IReadOnlyModificationCommand> commands = [];
    private string? sql;
    public override IReadOnlyList<IReadOnlyModificationCommand> ModificationCommands => commands;
    public override bool RequiresTransaction => true;
    private bool moreBatchesExpected;
    public override bool AreMoreBatchesExpected => moreBatchesExpected;
    public override bool TryAddCommand(IReadOnlyModificationCommand command)
    {
        if (commands.Count != 0) return false;
        commands.Add(command);
        return true;
    }
    public override void Complete(bool moreBatchesExpected)
    {
        this.moreBatchesExpected = moreBatchesExpected;
        var command = commands.Single();
        var text = new StringBuilder();
        var generator = dependencies.UpdateSqlGenerator;
        switch (command.EntityState)
        {
            case EntityState.Added: generator.AppendInsertOperation(text, command, 0, out _); break;
            case EntityState.Modified: generator.AppendUpdateOperation(text, command, 0, out _); break;
            case EntityState.Deleted: generator.AppendDeleteOperation(text, command, 0, out _); break;
            default: throw new InvalidOperationException("Unexpected modification state.");
        }
        sql = text.ToString();
    }
    private System.Data.Common.DbCommand CreateCommand(IRelationalConnection connection)
    {
        var command = connection.DbConnection.CreateCommand();
        try
        {
            command.CommandText = sql ?? throw new InvalidOperationException("Batch is incomplete.");
            command.Transaction = connection.CurrentTransaction?.GetDbTransaction();
            if (connection.CommandTimeout is int timeout) command.CommandTimeout = timeout;
            var columns = commands.Single().ColumnModifications;
            bool positional = ((TrixDbConnection)connection.DbConnection).Dialect == TrixDbDialect.MySql;
            void Add(IColumnModification column, bool original)
            {
                var name = positional ? "p" + command.Parameters.Count :
                    original ? column.OriginalParameterName! : column.ParameterName!;
                if (!positional && command.Parameters.Contains(name)) return;
                command.Parameters.Add(column.TypeMapping!.CreateParameter(command, name,
                    original ? column.OriginalValue : column.Value, column.IsNullable));
            }
            foreach (var column in columns.Where(c => c.IsWrite && c.UseCurrentValueParameter)) Add(column, false);
            foreach (var column in columns.Where(c => c.IsCondition))
            {
                if (column.UseOriginalValueParameter && column.OriginalValue != null) Add(column, true);
                else if (!column.UseOriginalValueParameter && column.UseCurrentValueParameter && column.Value != null)
                    Add(column, false);
            }
            var reads = columns.Where(c => c.IsRead).ToArray();
            if (reads.Length != 0)
            {
                if (commands.Single().EntityState != EntityState.Added || reads.Length != 1 || !reads[0].IsKey)
                    throw new NotSupportedException("Only a single generated key can be read from an insert receipt.");
                ((TrixDbCommand)command).GeneratedKeyColumns = reads.Select(c => c.ColumnName).ToArray();
            }
            return command;
        }
        catch { command.Dispose(); throw; }
    }

    private void ApplyResult(System.Data.Common.DbCommand command, int count)
    {
        if (count != 1) throw new DbUpdateConcurrencyException($"Expected one affected row, received {count}.");
        var reads = commands.Single().ColumnModifications.Where(c => c.IsRead).ToArray();
        if (reads.Length == 0) return;
        var keys = ((TrixDbCommand)command).GeneratedKeys;
        if (keys.Count != 1 || keys[0].Length != 1)
            throw new InvalidOperationException("The insert did not return exactly one generated key.");
        object? value = keys[0][0];
        if (reads[0].TypeMapping?.Converter is { } converter) value = converter.ConvertFromProvider(value);
        var type = reads[0].Property!.ClrType;
        if (value != null && !type.IsInstanceOfType(value))
            value = Convert.ChangeType(value, Nullable.GetUnderlyingType(type) ?? type, System.Globalization.CultureInfo.InvariantCulture);
        reads[0].Value = value;
    }

    public override void Execute(IRelationalConnection connection)
    {
        connection.Open();
        try
        {
            using var command = CreateCommand(connection);
            ApplyResult(command, command.ExecuteNonQuery());
        }
        finally { connection.Close(); }
    }
    public override async Task ExecuteAsync(IRelationalConnection connection, CancellationToken cancellationToken = default)
    {
        await connection.OpenAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            await using var command = CreateCommand(connection);
            var count = await command.ExecuteNonQueryAsync(cancellationToken).ConfigureAwait(false);
            ApplyResult(command, count);
        }
        finally { await connection.CloseAsync().ConfigureAwait(false); }
    }
}

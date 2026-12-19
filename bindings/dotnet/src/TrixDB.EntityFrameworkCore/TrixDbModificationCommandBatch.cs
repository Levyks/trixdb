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
    public override void Execute(IRelationalConnection connection)
    {
        var modification = commands.Single();
        connection.Open();
        try
        {
            using var command = connection.DbConnection.CreateCommand();
            command.CommandText = sql ?? throw new InvalidOperationException("Batch is incomplete.");
            command.Transaction = connection.CurrentTransaction?.GetDbTransaction();
            if (connection.CommandTimeout is int timeout) command.CommandTimeout = timeout;
            var columns = modification.ColumnModifications;
            foreach (var column in columns.Where(c => c.IsWrite && c.UseCurrentValueParameter))
                command.Parameters.Add(column.TypeMapping!.CreateParameter(command, column.ParameterName!, column.Value, column.IsNullable));
            foreach (var column in columns.Where(c => c.IsCondition && c.UseOriginalValueParameter))
                command.Parameters.Add(column.TypeMapping!.CreateParameter(command, column.OriginalParameterName!, column.OriginalValue, column.IsNullable));
            foreach (var column in columns.Where(c => c.IsCondition && c.UseCurrentValueParameter && !c.IsWrite))
                command.Parameters.Add(column.TypeMapping!.CreateParameter(command, column.ParameterName!, column.Value, column.IsNullable));
            var reads = columns.Where(c => c.IsRead).ToArray();
            if (reads.Length != 0)
                ((TrixDbCommand)command).GeneratedKeyColumns = reads.Select(c => c.ColumnName).ToArray();
            int count;
            try { count = command.ExecuteNonQuery(); }
            catch (ArgumentException e) { throw new InvalidOperationException($"Modification SQL: {command.CommandText}; parameter count: {command.Parameters.Count}", e); }
            if (count != 1) throw new DbUpdateConcurrencyException($"Expected one affected row, received {count}.");
            if (reads.Length != 0)
            {
                if (modification.EntityState != EntityState.Added || reads.Length != 1 || !reads[0].IsKey)
                    throw new NotSupportedException("Only a single generated key can be read from an insert receipt.");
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
        }
        finally { connection.Close(); }
    }
    public override Task ExecuteAsync(IRelationalConnection connection, CancellationToken cancellationToken = default)
    {
        cancellationToken.ThrowIfCancellationRequested();
        Execute(connection);
        return Task.CompletedTask;
    }
}




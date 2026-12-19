using System.Text;
using Microsoft.EntityFrameworkCore.Update;
using Microsoft.EntityFrameworkCore.Storage;
using TrixDB;

namespace TrixDB.EntityFrameworkCore;

public sealed class TrixDbUpdateSqlGenerator(
    UpdateSqlGeneratorDependencies dependencies, TrixDbSingletonOptions options)
    : UpdateAndSelectSqlGenerator(dependencies)
{
    public override ResultSetMapping AppendInsertOperation(
        StringBuilder builder, IReadOnlyModificationCommand command, int commandPosition, out bool requiresTransaction)
    {
        var writes = command.ColumnModifications.Where(c => c.IsWrite).ToList();
        if (writes.Count == 0 && command.ColumnModifications.FirstOrDefault() is { } column)
        {
            builder.Append("INSERT INTO ");
            SqlGenerationHelper.DelimitIdentifier(builder, command.TableName, command.Schema);
            builder.Append(" (");
            SqlGenerationHelper.DelimitIdentifier(builder, column.ColumnName);
            builder.Append(") VALUES (DEFAULT)").AppendLine(SqlGenerationHelper.StatementTerminator);
        }
        else AppendInsertCommand(builder, command.TableName, command.Schema, writes, []);
        requiresTransaction = false;
        return ResultSetMapping.NoResults;
    }
    protected override void AppendIdentityWhereCondition(StringBuilder builder, IColumnModification column)
    {
        SqlGenerationHelper.DelimitIdentifier(builder, column.ColumnName);
        builder.Append(options.Dialect == TrixDbDialect.MySql ? " = LAST_INSERT_ID()" : " = :unsupported_identity");
        if (options.Dialect == TrixDbDialect.Oracle)
            throw new NotSupportedException("Oracle identity retrieval requires a RETURNING output bind.");
    }
    protected override void AppendRowsAffectedWhereCondition(StringBuilder builder, int expectedRowsAffected)
        => builder.Append("ROW_COUNT() = ").Append(expectedRowsAffected);
    protected override ResultSetMapping AppendSelectAffectedCountCommand(
        StringBuilder builder, string name, string? schema, int commandPosition)
        => throw new NotSupportedException("Use the command's affected row count for concurrency checking.");
    public override ResultSetMapping AppendUpdateOperation(
        StringBuilder builder, IReadOnlyModificationCommand command, int commandPosition, out bool requiresTransaction)
    {
        AppendUpdateCommand(builder, command.TableName, command.Schema,
            command.ColumnModifications.Where(c => c.IsWrite).ToList(), [],
            command.ColumnModifications.Where(c => c.IsCondition).ToList());
        requiresTransaction = false;
        return ResultSetMapping.NoResults;
    }
    public override ResultSetMapping AppendDeleteOperation(
        StringBuilder builder, IReadOnlyModificationCommand command, int commandPosition, out bool requiresTransaction)
    {
        AppendDeleteCommand(builder, command.TableName, command.Schema, [],
            command.ColumnModifications.Where(c => c.IsCondition).ToList());
        requiresTransaction = false;
        return ResultSetMapping.NoResults;
    }
    public override string GenerateNextSequenceValueOperation(string name, string? schema)
    {
        if (options.Dialect != TrixDbDialect.Oracle)
            throw new NotSupportedException("MySQL does not support sequences.");
        return SqlGenerationHelper.DelimitIdentifier(name, schema) + ".NEXTVAL";
    }
}



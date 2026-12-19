using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Metadata;
using Microsoft.EntityFrameworkCore.Migrations;
using Microsoft.EntityFrameworkCore.Migrations.Operations;
using Microsoft.EntityFrameworkCore.Storage;
using TrixDB;

namespace TrixDB.EntityFrameworkCore;

public sealed class TrixDbDatabaseCreator(
    RelationalDatabaseCreatorDependencies dependencies)
    : RelationalDatabaseCreator(dependencies)
{
    public override bool Exists()
    {
        Dependencies.Connection.Open();
        Dependencies.Connection.Close();
        return true;
    }
    public override bool HasTables()
    {
        Dependencies.Connection.Open();
        try
        {
            return Dependencies.Connection.DbConnection.GetSchema("Tables").Rows.Cast<System.Data.DataRow>()
                .Any(row => string.Equals(Convert.ToString(row["TABLE_SCHEMA"]), "DEFAULT", StringComparison.OrdinalIgnoreCase));
        }
        finally { Dependencies.Connection.Close(); }
    }
    public override void Create() => throw new NotSupportedException("Create the TrixDB database through its data source.");
    public override void Delete() => throw new NotSupportedException("Delete the TrixDB database through its owner.");
}

public sealed class TrixDbHistoryRepository(
    HistoryRepositoryDependencies dependencies, TrixDbSingletonOptions options) : HistoryRepository(dependencies), IHistoryRepository
{
    private IMigrationsDatabaseLock? activeLock;
    public override LockReleaseBehavior LockReleaseBehavior => LockReleaseBehavior.Explicit;
    public override bool Exists()
    {
        Dependencies.Connection.Open();
        try
        {
            var tables = Dependencies.Connection.DbConnection.GetSchema("Tables");
            return tables.Rows.Cast<System.Data.DataRow>().Any(row =>
                string.Equals(Convert.ToString(row["TABLE_NAME"]), TableName, StringComparison.OrdinalIgnoreCase)
                && string.Equals(Convert.ToString(row["TABLE_SCHEMA"]), TableSchema ?? "DEFAULT", StringComparison.OrdinalIgnoreCase));
        }
        finally { Dependencies.Connection.Close(); }
    }
    public override Task<bool> ExistsAsync(CancellationToken cancellationToken = default)
    {
        cancellationToken.ThrowIfCancellationRequested();
        return Task.FromResult(Exists());
    }
    protected override string ExistsSql
    {
        get
        {
            var name = TableName.Replace("'", "''");
            return options.Dialect == TrixDbDialect.Oracle
                ? $"SELECT COUNT(*) FROM USER_TABLES WHERE UPPER(TABLE_NAME) = UPPER('{name}')"
                : $"SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = DATABASE() AND UPPER(TABLE_NAME) = UPPER('{name}')";
        }
    }
    protected override bool InterpretExistsResult(object? value) => Convert.ToInt64(value) > 0;
    bool IHistoryRepository.CreateIfNotExists()
    {
        try
        {
            if (Exists()) return false;
            Create();
            return true;
        }
        catch { activeLock?.Dispose(); throw; }
    }
    async Task<bool> IHistoryRepository.CreateIfNotExistsAsync(CancellationToken cancellationToken)
    {
        try
        {
            if (await ExistsAsync(cancellationToken).ConfigureAwait(false)) return false;
            await CreateAsync(cancellationToken).ConfigureAwait(false);
            return true;
        }
        catch
        {
            if (activeLock != null) await activeLock.DisposeAsync().ConfigureAwait(false);
            throw;
        }
    }
    public override string GetCreateIfNotExistsScript()
    {
        var sql = GetCreateScript();
        if (options.Dialect == TrixDbDialect.MySql)
            return sql.Replace("CREATE TABLE ", "CREATE TABLE IF NOT EXISTS ", StringComparison.Ordinal);
        var statement = sql.Trim().TrimEnd(';').Replace("'", "''");
        return $"BEGIN EXECUTE IMMEDIATE '{statement}'; EXCEPTION WHEN OTHERS THEN IF SQLCODE != -955 THEN RAISE; END IF; END;\n";
    }
    public override string GetBeginIfNotExistsScript(string migrationId)
        => throw new NotSupportedException("Conditional migration scripts are not supported.");
    public override string GetBeginIfExistsScript(string migrationId)
        => throw new NotSupportedException("Conditional migration scripts are not supported.");
    public override string GetEndIfScript()
        => throw new NotSupportedException("Conditional migration scripts are not supported.");
    public override IMigrationsDatabaseLock AcquireDatabaseLock()
        => activeLock = TrixDbMigrationGate.Enter(this, Dependencies.Connection, false, default).GetAwaiter().GetResult();
    public override async Task<IMigrationsDatabaseLock> AcquireDatabaseLockAsync(CancellationToken cancellationToken = default)
        => activeLock = await TrixDbMigrationGate.Enter(this, Dependencies.Connection, true, cancellationToken).ConfigureAwait(false);

}

public sealed class TrixDbMigrationsSqlGenerator(
    MigrationsSqlGeneratorDependencies dependencies, TrixDbSingletonOptions options)
    : MigrationsSqlGenerator(dependencies)
{
    // The driver executes one statement per command. End each data operation row
    // independently while retaining EF's property mapping and literal generation.
    protected override void Generate(InsertDataOperation operation, IModel? model, MigrationCommandListBuilder builder, bool terminate = true)
    {
        foreach (var command in GenerateModificationCommands(operation, model))
        {
            var sql = new System.Text.StringBuilder();
            SqlGenerator.AppendInsertOperation(sql, command, 0);
            builder.Append(sql.ToString());
            EndStatement(builder);
        }
    }
    protected override void Generate(UpdateDataOperation operation, IModel? model, MigrationCommandListBuilder builder)
    {
        foreach (var command in GenerateModificationCommands(operation, model))
        {
            var sql = new System.Text.StringBuilder();
            SqlGenerator.AppendUpdateOperation(sql, command, 0);
            builder.Append(sql.ToString());
            EndStatement(builder);
        }
    }
    protected override void Generate(DeleteDataOperation operation, IModel? model, MigrationCommandListBuilder builder)
    {
        foreach (var command in GenerateModificationCommands(operation, model))
        {
            var sql = new System.Text.StringBuilder();
            SqlGenerator.AppendDeleteOperation(sql, command, 0);
            builder.Append(sql.ToString());
            EndStatement(builder);
        }
    }
    public override IReadOnlyList<MigrationCommand> Generate(IReadOnlyList<MigrationOperation> operations, IModel? model = null,
        MigrationsSqlGenerationOptions options = MigrationsSqlGenerationOptions.Default)
    {
        var commands = new List<MigrationCommand>();
        foreach (var operation in operations)
        {
            var generated = base.Generate([operation], model, options);
            bool ddl = operation is not (InsertDataOperation or UpdateDataOperation or DeleteDataOperation or SqlOperation);
            foreach (var command in generated)
                commands.Add(ddl && !command.TransactionSuppressed
                    ? new MigrationCommand(Dependencies.CommandBuilderFactory.Create().Append(command.CommandText).Build(),
                        Dependencies.CurrentContext.Context, Dependencies.Logger, transactionSuppressed: true)
                    : command);
        }
        return commands;
    }
    protected override void ColumnDefinition(string? schema, string table, string name,
        ColumnOperation operation, IModel? model, MigrationCommandListBuilder builder)
    {
        base.ColumnDefinition(schema, table, name, operation, model, builder);
        var column = model?.GetRelationalModel().FindTable(table, schema)?.FindColumn(name);
        var generated = column?.PropertyMappings.Any(p => p.Property.ValueGenerated == Microsoft.EntityFrameworkCore.Metadata.ValueGenerated.OnAdd
            && p.Property.IsPrimaryKey() && (p.Property.ClrType == typeof(int) || p.Property.ClrType == typeof(long))) == true;
        if (generated && operation.DefaultValue == null && operation.DefaultValueSql == null)
            builder.Append(options.Dialect == TrixDbDialect.MySql ? " AUTO_INCREMENT" : " GENERATED BY DEFAULT AS IDENTITY");
    }
}

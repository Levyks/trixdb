using Microsoft.Extensions.DependencyInjection.Extensions;
using Microsoft.EntityFrameworkCore;
using TrixDB;
using Microsoft.EntityFrameworkCore.Infrastructure;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.EntityFrameworkCore.Metadata.Conventions.Infrastructure;
using Microsoft.EntityFrameworkCore.Query;
using Microsoft.EntityFrameworkCore.Storage;
using Microsoft.EntityFrameworkCore.Update;
using Microsoft.EntityFrameworkCore.Migrations;
using Microsoft.EntityFrameworkCore.Scaffolding;
using Microsoft.Extensions.DependencyInjection;

namespace TrixDB.EntityFrameworkCore;

public static class TrixDbServiceCollectionExtensions
{
    public static IServiceCollection AddEntityFrameworkTrixDB(this IServiceCollection services)
    {
        services.AddSingleton<TrixDbSingletonOptions>();
        services.AddSingleton<ISingletonOptions>(p => p.GetRequiredService<TrixDbSingletonOptions>());
        services.TryAddEnumerable(ServiceDescriptor.Scoped<IMethodCallTranslatorPlugin, TrixDbMethodCallTranslatorPlugin>());
        services.TryAddSingleton<IDatabaseModelFactory, TrixDbDatabaseModelFactory>();
        new EntityFrameworkRelationalServicesBuilder(services)
            .TryAdd<LoggingDefinitions, TrixDbLoggingDefinitions>()
            .TryAdd<IDatabaseProvider, DatabaseProvider<TrixDbOptionsExtension>>()
            .TryAdd<IProviderConventionSetBuilder, TrixDbConventionSetBuilder>()
            .TryAdd<IRelationalTypeMappingSource, TrixDbTypeMappingSource>()
            .TryAdd<ISqlGenerationHelper, TrixDbSqlGenerationHelper>()
            .TryAdd<IRelationalConnection, TrixDbRelationalConnection>()
            .TryAdd<IQuerySqlGeneratorFactory, TrixDbQuerySqlGeneratorFactory>()
            .TryAdd<IUpdateSqlGenerator, TrixDbUpdateSqlGenerator>()
            .TryAdd<IModificationCommandBatchFactory, TrixDbModificationCommandBatchFactory>()
            .TryAdd<IRelationalDatabaseCreator, TrixDbDatabaseCreator>()
            .TryAdd<IHistoryRepository, TrixDbHistoryRepository>()
            .TryAdd<IMigrationsSqlGenerator, TrixDbMigrationsSqlGenerator>()
            .TryAddCoreServices();
        return services;
    }
}

public sealed class TrixDbLoggingDefinitions : RelationalLoggingDefinitions { }

public sealed class TrixDbRelationalConnection(RelationalConnectionDependencies dependencies)
    : RelationalConnection(dependencies)
{
    private TrixDbDataSource? ownedSource;
    protected override System.Data.Common.DbConnection CreateDbConnection()
    {
        var options = Dependencies.ContextOptions.FindExtension<TrixDbOptionsExtension>()!;
        var source = options.Source ?? (ownedSource ??= TrixDbDataSource.Create(options.SourceConnectionString!));
        return source.CreateConnection();
    }
    public override void Dispose()
    {
        base.Dispose();
        ownedSource?.Dispose();
        ownedSource = null;
    }
    public override async ValueTask DisposeAsync()
    {
        await base.DisposeAsync().ConfigureAwait(false);
        if (ownedSource != null) await ownedSource.DisposeAsync().ConfigureAwait(false);
        ownedSource = null;
    }
}







public sealed class TrixDbConventionSetBuilder(
    ProviderConventionSetBuilderDependencies dependencies,
    RelationalConventionSetBuilderDependencies relationalDependencies)
    : RelationalConventionSetBuilder(dependencies, relationalDependencies)
{
}

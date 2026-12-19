using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Infrastructure;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.EntityFrameworkCore.Metadata.Conventions.Infrastructure;
using Microsoft.EntityFrameworkCore.Query;
using Microsoft.EntityFrameworkCore.Storage;
using Microsoft.EntityFrameworkCore.Update;
using Microsoft.EntityFrameworkCore.Migrations;
using Microsoft.Extensions.DependencyInjection;

namespace TrixDB.EntityFrameworkCore;

public static class TrixDbServiceCollectionExtensions
{
    public static IServiceCollection AddEntityFrameworkTrixDB(this IServiceCollection services)
    {
        services.AddSingleton<TrixDbSingletonOptions>();
        new EntityFrameworkRelationalServicesBuilder(services)
            .TryAdd<LoggingDefinitions, TrixDbLoggingDefinitions>()
            .TryAdd<IDatabaseProvider, DatabaseProvider<TrixDbOptionsExtension>>()
            .TryAdd<ISingletonOptions>(p => p.GetRequiredService<TrixDbSingletonOptions>())
            .TryAdd<IRelationalTypeMappingSource, TrixDbTypeMappingSource>()
            .TryAdd<ISqlGenerationHelper, TrixDbSqlGenerationHelper>()
            .TryAdd<IRelationalConnection, TrixDbRelationalConnection>()
            .TryAdd<IQuerySqlGeneratorFactory, TrixDbQuerySqlGeneratorFactory>()
            .TryAdd<IUpdateSqlGenerator, TrixDbUpdateSqlGenerator>()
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
    protected override System.Data.Common.DbConnection CreateDbConnection()
        => Dependencies.ContextOptions
            .FindExtension<TrixDbOptionsExtension>()!.Source!.CreateConnection();
}


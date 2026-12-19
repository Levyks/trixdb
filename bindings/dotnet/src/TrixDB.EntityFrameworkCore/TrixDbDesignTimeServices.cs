using Microsoft.EntityFrameworkCore.Design;
using Microsoft.EntityFrameworkCore.Scaffolding;
using Microsoft.EntityFrameworkCore.Scaffolding.Metadata;
using Microsoft.Extensions.DependencyInjection;
using TrixDB;

[assembly: DesignTimeProviderServices("TrixDB.EntityFrameworkCore.TrixDbDesignTimeServices")]

namespace TrixDB.EntityFrameworkCore;

public sealed class TrixDbDesignTimeServices : IDesignTimeServices
{
    public void ConfigureDesignTimeServices(IServiceCollection services)
    {
        services.AddEntityFrameworkTrixDB();
        new EntityFrameworkRelationalDesignServicesBuilder(services)
            .TryAdd<IDatabaseModelFactory, TrixDbDatabaseModelFactory>()
            .TryAdd<IProviderConfigurationCodeGenerator, TrixDbCodeGenerator>()
            .TryAddCoreServices();
    }
}

public sealed class TrixDbCodeGenerator(ProviderCodeGeneratorDependencies dependencies)
    : ProviderCodeGenerator(dependencies)
{
    public override Microsoft.EntityFrameworkCore.Design.MethodCallCodeFragment GenerateUseProvider(string connectionString,
        Microsoft.EntityFrameworkCore.Design.MethodCallCodeFragment? providerOptions)
        => new(typeof(TrixDbOptions).GetMethod(nameof(TrixDbOptions.UseTrixDB),
            [typeof(Microsoft.EntityFrameworkCore.DbContextOptionsBuilder), typeof(string)])!, connectionString);
}


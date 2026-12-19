using TrixDB;
using TrixDB.EntityFrameworkCore;
using TrixDB.SpecificationTests;

namespace TrixDB.SpecificationTests
{
    public sealed class TrixTestHelpers : RelationalTestHelpers
    {
        public static TrixTestHelpers Instance { get; } = new();
        public override LoggingDefinitions LoggingDefinitions { get; } = new TrixDbLoggingDefinitions();
        public override IServiceCollection AddProviderServices(IServiceCollection services) => services.AddEntityFrameworkTrixDB();
        public override DbContextOptionsBuilder UseProviderOptions(DbContextOptionsBuilder builder) =>
            TrixTestStore.UseSingleQuery(builder.UseTrixDB($"Data Source=helpers_{Guid.NewGuid():N};Mode=Memory;Dialect={TrixTestStore.Dialect}"));
    }
}

namespace Microsoft.EntityFrameworkCore
{
    // These fixtures exercise the upstream tests without provider-specific test overrides.
    public class ConcurrencyDetectorEnabledTrixTest(ConcurrencyDetectorEnabledTrixTest.TestFixture fixture)
        : ConcurrencyDetectorEnabledRelationalTestBase<ConcurrencyDetectorEnabledTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : ConcurrencyDetectorFixtureBase, ITestSqlLoggerFactory
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
            public TestSqlLoggerFactory TestSqlLoggerFactory => (TestSqlLoggerFactory)ListLoggerFactory;
        }
    }
    public class ConcurrencyDetectorDisabledTrixTest(ConcurrencyDetectorDisabledTrixTest.TestFixture fixture)
        : ConcurrencyDetectorDisabledRelationalTestBase<ConcurrencyDetectorDisabledTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : ConcurrencyDetectorFixtureBase, ITestSqlLoggerFactory
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
            public TestSqlLoggerFactory TestSqlLoggerFactory => (TestSqlLoggerFactory)ListLoggerFactory;
            public override DbContextOptionsBuilder AddOptions(DbContextOptionsBuilder builder)
                => builder.EnableThreadSafetyChecks(false);
        }
    }
    public class NotificationEntitiesTrixTest(NotificationEntitiesTrixTest.TestFixture fixture)
        : NotificationEntitiesTestBase<NotificationEntitiesTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : NotificationEntitiesFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }
    public class DesignTimeTrixTest(DesignTimeTrixTest.TestFixture fixture)
        : DesignTimeTestBase<DesignTimeTrixTest.TestFixture>(fixture)
    {
        protected override Assembly ProviderAssembly => typeof(TrixDbDesignTimeServices).Assembly;
        public class TestFixture : DesignTimeFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }
    public class CompositeKeyEndToEndTrixTest(CompositeKeyEndToEndTrixTest.TestFixture fixture)
        : CompositeKeyEndToEndTestBase<CompositeKeyEndToEndTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : CompositeKeyEndToEndFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }

    public class FieldsOnlyLoadTrixTest(FieldsOnlyLoadTrixTest.TestFixture fixture)
        : FieldsOnlyLoadTestBase<FieldsOnlyLoadTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : FieldsOnlyLoadFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }

    public class EntitySplittingTrixTest(NonSharedFixture fixture, ITestOutputHelper output)
        : EntitySplittingTestBase(fixture, output)
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }

    public class ManyToManyTrackingTrixTest(ManyToManyTrackingTrixTest.TestFixture fixture)
        : ManyToManyTrackingRelationalTestBase<ManyToManyTrackingTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : ManyToManyTrackingRelationalFixture, ITestSqlLoggerFactory
        {
            public TestSqlLoggerFactory TestSqlLoggerFactory => (TestSqlLoggerFactory)ListLoggerFactory;
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }

    public class StoreGeneratedTrixTest(StoreGeneratedTrixTest.TestFixture fixture)
        : StoreGeneratedTestBase<StoreGeneratedTrixTest.TestFixture>(fixture)
    {
        protected override void UseTransaction(DatabaseFacade facade, IDbContextTransaction transaction)
            => facade.UseTransaction(transaction.GetDbTransaction());
        public class TestFixture : StoreGeneratedFixtureBase
        {
            protected override string StoreName => nameof(StoreGeneratedTrixTest);
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }

    public class ConvertToProviderTypesTrixTest(ConvertToProviderTypesTrixTest.TestFixture fixture)
        : ConvertToProviderTypesTestBase<ConvertToProviderTypesTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : ConvertToProviderTypesFixtureBase, ITestSqlLoggerFactory
        {
            public override bool StrictEquality => true;
            public override bool SupportsAnsi => false;
            public override bool SupportsUnicodeToAnsiConversion => true;
            public override bool SupportsLargeStringComparisons => true;
            public override bool SupportsDecimalComparisons => true;
            public override bool SupportsBinaryKeys => true;
            public override DateTime DefaultDateTime => new();
            public override bool PreservesDateTimeKind => false;
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
            public TestSqlLoggerFactory TestSqlLoggerFactory => (TestSqlLoggerFactory)ListLoggerFactory;
        }
    }
    public class CustomConvertersTrixTest(CustomConvertersTrixTest.TestFixture fixture)
        : CustomConvertersTestBase<CustomConvertersTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : CustomConvertersFixtureBase, ITestSqlLoggerFactory
        {
            public override bool StrictEquality => true;
            public override bool SupportsAnsi => false;
            public override bool SupportsUnicodeToAnsiConversion => true;
            public override bool SupportsLargeStringComparisons => true;
            public override bool SupportsDecimalComparisons => true;
            public override bool SupportsBinaryKeys => true;
            public override DateTime DefaultDateTime => new();
            public override bool PreservesDateTimeKind => false;
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
            public TestSqlLoggerFactory TestSqlLoggerFactory => (TestSqlLoggerFactory)ListLoggerFactory;
        }
    }

    public abstract class FindTrixTest(FindTrixTest.TestFixture fixture) : FindTestBase<FindTrixTest.TestFixture>(fixture)
    {
        public class ViaSet(TestFixture fixture) : FindTrixTest(fixture)
        {
            protected override TestFinder Finder { get; } = new FindViaSetFinder();
        }
        public class ViaContext(TestFixture fixture) : FindTrixTest(fixture)
        {
            protected override TestFinder Finder { get; } = new FindViaContextFinder();
        }
        public class ViaNonGeneric(TestFixture fixture) : FindTrixTest(fixture)
        {
            protected override TestFinder Finder { get; } = new FindViaNonGenericContextFinder();
        }
        public class TestFixture : FindFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }

    public class KeysWithConvertersTrixTest(KeysWithConvertersTrixTest.TestFixture fixture)
        : KeysWithConvertersTestBase<KeysWithConvertersTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : KeysWithConvertersFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }

    public class ModelBuilding101TrixTest : ModelBuilding101RelationalTestBase
    {
        protected override DbContextOptionsBuilder ConfigureContext(DbContextOptionsBuilder builder)
            => TrixTestHelpers.Instance.UseProviderOptions(builder);
    }

    public class DataAnnotationTrixTest(DataAnnotationTrixTest.TestFixture fixture, ITestOutputHelper output)
        : DataAnnotationRelationalTestBase<DataAnnotationTrixTest.TestFixture>(fixture)
    {
        protected override TestHelpers TestHelpers => TrixTestHelpers.Instance;
        protected override void UseTransaction(DatabaseFacade facade, IDbContextTransaction transaction)
            => facade.UseTransaction(transaction.GetDbTransaction());
        public class TestFixture : DataAnnotationRelationalFixtureBase, ITestSqlLoggerFactory
        {
            public TestSqlLoggerFactory TestSqlLoggerFactory => (TestSqlLoggerFactory)ListLoggerFactory;
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }

    public class WithConstructorsTrixTest(WithConstructorsTrixTest.TestFixture fixture)
        : WithConstructorsTestBase<WithConstructorsTrixTest.TestFixture>(fixture)
    {
        protected override void UseTransaction(DatabaseFacade facade, IDbContextTransaction transaction)
            => facade.UseTransaction(transaction.GetDbTransaction());
        public class TestFixture : WithConstructorsFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
            protected override void OnModelCreating(ModelBuilder modelBuilder, DbContext context)
            {
                base.OnModelCreating(modelBuilder, context);
                modelBuilder.Entity<BlogQuery>().HasNoKey().ToSqlQuery("SELECT * FROM Blog");
            }
        }
    }

    public class TableSplittingTrixTest(NonSharedFixture fixture, ITestOutputHelper output)
        : TableSplittingTestBase(fixture, output)
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }

    public class TPTTableSplittingTrixTest(NonSharedFixture fixture, ITestOutputHelper output)
        : TPTTableSplittingTestBase(fixture, output)
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }

    public class TrixF1Fixture : F1RelationalFixture<byte[]>
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        public override TestHelpers TestHelpers => TrixTestHelpers.Instance;
    }
    public class OptimisticConcurrencyTrixTest(TrixF1Fixture fixture)
        : OptimisticConcurrencyRelationalTestBase<TrixF1Fixture, byte[]>(fixture)
    {
        protected override void UseTransaction(DatabaseFacade facade, IDbContextTransaction transaction)
            => facade.UseTransaction(transaction.GetDbTransaction());
    }

    public class TransactionTrixTest(TransactionTrixTest.TestFixture fixture) : TransactionTestBase<TransactionTrixTest.TestFixture>(fixture)
    {
        protected override bool SnapshotSupported => false;
        protected override DbContext CreateContextWithConnectionString() => new(new DbContextOptionsBuilder()
            .UseTrixDB(TestStore.ConnectionString).ConfigureWarnings(w => w.Log(RelationalEventId.AmbientTransactionWarning))
            .UseInternalServiceProvider(fixture.ServiceProvider).Options);
        public class TestFixture : TransactionFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
            public override async Task ReseedAsync()
            {
                using var context = CreateContext();
                context.Set<TransactionCustomer>().RemoveRange(await context.Set<TransactionCustomer>().ToListAsync());
                context.Set<TransactionOrder>().RemoveRange(await context.Set<TransactionOrder>().ToListAsync());
                await context.SaveChangesAsync();
                await SeedAsync(context);
            }
            public override DbContextOptionsBuilder AddOptions(DbContextOptionsBuilder builder) => base.AddOptions(builder)
                .ConfigureWarnings(w => w.Log(RelationalEventId.AmbientTransactionWarning));
        }
    }

    public class PropertyValuesTrixTest(PropertyValuesTrixTest.TestFixture fixture)
        : PropertyValuesRelationalTestBase<PropertyValuesTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : PropertyValuesRelationalFixture
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }

    public class ComplexTypesTrackingTrixTest(ComplexTypesTrackingTrixTest.TestFixture fixture, ITestOutputHelper output)
        : ComplexTypesTrackingRelationalTestBase<ComplexTypesTrackingTrixTest.TestFixture>(fixture, output)
    {
        public class TestFixture : RelationalFixtureBase, ITestSqlLoggerFactory
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }

    public class StoreGeneratedFixupTrixTest(StoreGeneratedFixupTrixTest.TestFixture fixture)
        : StoreGeneratedFixupRelationalTestBase<StoreGeneratedFixupTrixTest.TestFixture>(fixture)
    {
        protected override bool EnforcesFKs => true;
        protected override void UseTransaction(DatabaseFacade facade, IDbContextTransaction transaction)
            => facade.UseTransaction(transaction.GetDbTransaction());
        public class TestFixture : StoreGeneratedFixupRelationalFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }

    public class LoadTrixTest(LoadTrixTest.TestFixture fixture) : LoadTestBase<LoadTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : LoadFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }

    public class ValueConvertersEndToEndTrixTest(ValueConvertersEndToEndTrixTest.TestFixture fixture)
        : ValueConvertersEndToEndTestBase<ValueConvertersEndToEndTrixTest.TestFixture>(fixture)
    {
        public class TestFixture : ValueConvertersEndToEndFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }
}

namespace Microsoft.EntityFrameworkCore.Update
{
    public class StoreValueGenerationTrixTest(StoreValueGenerationTrixTest.TestFixture fixture)
        : StoreValueGenerationTestBase<StoreValueGenerationTrixTest.TestFixture>(fixture)
    {
        protected override int ShouldExecuteInNumberOfCommands(EntityState firstOperationType,
            EntityState? secondOperationType, GeneratedValues generatedValues, bool withSameEntityType)
            => secondOperationType is null ? 1 : 2;
        public class TestFixture : StoreValueGenerationFixtureBase
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }

    public class UpdatesTrixTest(UpdatesTrixTest.TestFixture fixture) : UpdatesRelationalTestBase<UpdatesTrixTest.TestFixture>(fixture)
    {
        public override void Identifiers_are_generated_correctly()
        {
            using var context = CreateContext();
            var entityType = context.Model.FindEntityType(typeof(
                Microsoft.EntityFrameworkCore.TestModels.UpdatesModel.LoginEntityTypeWithAnExtremelyLongAndOverlyConvolutedNameThatIsUsedToVerifyThatTheStoreIdentifierGenerationLengthLimitIsWorkingCorrectly));
            Assert.Equal("LoginEntityTypeWithAnExtremelyLongAndOverlyConvolutedNameThatIsUsedToVerifyThatTheStoreIdentifierGenerationLengthLimitIsWorkingCorrectly", entityType.GetTableName());
            Assert.Equal("PK_LoginEntityTypeWithAnExtremelyLongAndOverlyConvolutedNameThatIsUsedToVerifyThatTheStoreIdentifierGenerationLengthLimitIsWorkingCorrectly", entityType.GetKeys().Single().GetName());
            Assert.Equal("FK_LoginEntityTypeWithAnExtremelyLongAndOverlyConvolutedNameThatIsUsedToVerifyThatTheStoreIdentifierGenerationLengthLimitIsWorkingCorrectly_Profile_ProfileId_ProfileId1_ProfileId3_ProfileId4_ProfileId5_ProfileId6_ProfileId7_ProfileId8_ProfileId9_ProfileId10_ProfileId11_ProfileId12_ProfileId13_ProfileId14", entityType.GetForeignKeys().Single().GetConstraintName());
            Assert.Equal("IX_LoginEntityTypeWithAnExtremelyLongAndOverlyConvolutedNameThatIsUsedToVerifyThatTheStoreIdentifierGenerationLengthLimitIsWorkingCorrectly_ProfileId_ProfileId1_ProfileId3_ProfileId4_ProfileId5_ProfileId6_ProfileId7_ProfileId8_ProfileId9_ProfileId10_ProfileId11_ProfileId12_ProfileId13_ProfileId14_ExtraProperty", entityType.GetIndexes().Single().GetDatabaseName());
        }
        public class TestFixture : UpdatesRelationalFixture
        {
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        }
    }

    public class NonSharedUpdatesTrixTest(NonSharedFixture fixture) : NonSharedModelUpdatesTestBase(fixture)
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }
}

namespace Microsoft.EntityFrameworkCore.BulkUpdates
{
    public class NorthwindBulkUpdatesTrixFixture : NorthwindBulkUpdatesRelationalFixture<NoopModelCustomizer>
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        protected override Type ContextType => typeof(Microsoft.EntityFrameworkCore.TestModels.Northwind.NorthwindContext);
    }
    public class NorthwindBulkUpdatesTrixTest(NorthwindBulkUpdatesTrixFixture fixture, ITestOutputHelper output)
        : NorthwindBulkUpdatesRelationalTestBase<NorthwindBulkUpdatesTrixFixture>(fixture, output);

    public class NonSharedModelBulkUpdatesTrixTest(NonSharedFixture fixture)
        : NonSharedModelBulkUpdatesRelationalTestBase(fixture)
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }

    public class TPHInheritanceBulkUpdatesTrixFixture : TPHInheritanceBulkUpdatesFixture
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }
    public class TPHFiltersInheritanceBulkUpdatesTrixFixture : TPHInheritanceBulkUpdatesTrixFixture
    {
        public override bool EnableFilters => true;
    }
    public class TPHInheritanceBulkUpdatesTrixTest(TPHInheritanceBulkUpdatesTrixFixture fixture, ITestOutputHelper output)
        : TPHInheritanceBulkUpdatesTestBase<TPHInheritanceBulkUpdatesTrixFixture>(fixture, output);
    public class TPHFiltersInheritanceBulkUpdatesTrixTest(TPHFiltersInheritanceBulkUpdatesTrixFixture fixture, ITestOutputHelper output)
        : FiltersInheritanceBulkUpdatesRelationalTestBase<TPHFiltersInheritanceBulkUpdatesTrixFixture>(fixture, output)
    {
        protected override void ClearLog() => fixture.TestSqlLoggerFactory.Clear();
    }

    public class TPTInheritanceBulkUpdatesTrixFixture : TPTInheritanceBulkUpdatesFixture
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }
    public class TPTFiltersInheritanceBulkUpdatesTrixFixture : TPTInheritanceBulkUpdatesTrixFixture
    {
        public override bool EnableFilters => true;
    }
    public class TPTInheritanceBulkUpdatesTrixTest(TPTInheritanceBulkUpdatesTrixFixture fixture, ITestOutputHelper output)
        : TPTInheritanceBulkUpdatesTestBase<TPTInheritanceBulkUpdatesTrixFixture>(fixture, output);
    public class TPTFiltersInheritanceBulkUpdatesTrixTest(TPTFiltersInheritanceBulkUpdatesTrixFixture fixture, ITestOutputHelper output)
        : TPTFiltersInheritanceBulkUpdatesTestBase<TPTFiltersInheritanceBulkUpdatesTrixFixture>(fixture, output)
    {
        protected override void ClearLog() => fixture.TestSqlLoggerFactory.Clear();
    }

    public class TPCInheritanceBulkUpdatesTrixFixture : TPCInheritanceBulkUpdatesFixture
    {
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
    }
    public class TPCFiltersInheritanceBulkUpdatesTrixFixture : TPCInheritanceBulkUpdatesTrixFixture
    {
        public override bool EnableFilters => true;
    }
    public class TPCInheritanceBulkUpdatesTrixTest(TPCInheritanceBulkUpdatesTrixFixture fixture, ITestOutputHelper output)
        : TPCInheritanceBulkUpdatesTestBase<TPCInheritanceBulkUpdatesTrixFixture>(fixture, output);
    public class TPCFiltersInheritanceBulkUpdatesTrixTest(TPCFiltersInheritanceBulkUpdatesTrixFixture fixture, ITestOutputHelper output)
        : TPCFiltersInheritanceBulkUpdatesTestBase<TPCFiltersInheritanceBulkUpdatesTrixFixture>(fixture, output)
    {
        protected override void ClearLog() => fixture.TestSqlLoggerFactory.Clear();
    }
}

namespace Microsoft.EntityFrameworkCore.Migrations
{
    public class MigrationsTrixTest : MigrationsTestBase<MigrationsTrixTest.TestFixture>
    {
        public MigrationsTrixTest(TestFixture fixture, ITestOutputHelper output) : base(fixture)
        {
            fixture.TestSqlLoggerFactory.Clear();
            fixture.TestSqlLoggerFactory.SetTestOutputHelper(output);
        }
        protected override string NonDefaultCollation => TrixTestStore.Dialect == TrixDbDialect.MySql ? "utf8mb4_bin" : "BINARY_CI";
        public override Task Add_required_primitive_collection_with_custom_default_value_sql_to_existing_table()
            => Add_required_primitive_collection_with_custom_default_value_sql_to_existing_table_core("'[]'");
        public override Task Add_required_primitve_collection_with_custom_default_value_sql_to_existing_table()
            => Add_required_primitve_collection_with_custom_default_value_sql_to_existing_table_core("'[]'");
        public class TestFixture : MigrationsFixtureBase
        {
            protected override string StoreName => nameof(MigrationsTrixTest);
            protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
            public override RelationalTestHelpers TestHelpers => TrixTestHelpers.Instance;
        }
    }
}

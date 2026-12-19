// Model configuration adapted from EF Core 10.0.4's MIT-licensed GraphUpdatesSqliteTestBase.
using TrixDB.SpecificationTests;
namespace Microsoft.EntityFrameworkCore;

public abstract class TrixGraphUpdatesTestBase<TFixture>(TFixture fixture) : GraphUpdatesTestBase<TFixture>(fixture)
    where TFixture : TrixGraphUpdatesTestBase<TFixture>.TrixGraphFixtureBase, new()
{
    protected override IQueryable<Root> ModifyQueryRoot(IQueryable<Root> query) => query.AsSplitQuery();
    protected override void UseTransaction(DatabaseFacade facade, IDbContextTransaction transaction)
        => facade.UseTransaction(transaction.GetDbTransaction());

    public abstract class TrixGraphFixtureBase : GraphUpdatesFixtureBase
    {
        public TestSqlLoggerFactory TestSqlLoggerFactory => (TestSqlLoggerFactory)ListLoggerFactory;
        protected override ITestStoreFactory TestStoreFactory => TrixTestStoreFactory.Instance;
        public override DbContextOptionsBuilder AddOptions(DbContextOptionsBuilder builder)
            => base.AddOptions(builder).EnableDetailedErrors();
        public override bool AutoDetectChanges => false;
        public override PoolableDbContext CreateContext()
        {
            var context = base.CreateContext();
            context.ChangeTracker.AutoDetectChangesEnabled = AutoDetectChanges;
            return context;
        }

        protected override void OnModelCreating(ModelBuilder modelBuilder, DbContext context)
        {
            base.OnModelCreating(modelBuilder, context);

            modelBuilder.Entity<OwnerRoot>(b =>
            {
                b.OwnsMany(
                    e => e.OptionalChildren, b =>
                    {
                        b.HasKey("Id");
                        b.OwnsMany(
                            e => e.Children, b =>
                            {
                                b.HasKey("Id");
                            });
                    });
                b.OwnsMany(
                    e => e.RequiredChildren, b =>
                    {
                        b.HasKey("Id");
                        b.OwnsMany(
                            e => e.Children, b =>
                            {
                                b.HasKey("Id");
                            });
                    });
            });

            modelBuilder.Entity<AccessState>(b =>
            {
                b.Property(e => e.AccessStateId).ValueGeneratedNever();
                b.HasData(new AccessState { AccessStateId = 1 });
            });

            modelBuilder.Entity<Cruiser>(b =>
            {
                b.Property(e => e.IdUserState).HasDefaultValue(1);
                b.HasOne(e => e.UserState).WithMany(e => e.Users).HasForeignKey(e => e.IdUserState);
            });

            modelBuilder.Entity<AccessStateWithSentinel>(b =>
            {
                b.Property(e => e.AccessStateWithSentinelId).ValueGeneratedNever();
                b.HasData(new AccessStateWithSentinel { AccessStateWithSentinelId = 1 });
            });

            modelBuilder.Entity<CruiserWithSentinel>(b =>
            {
                b.Property(e => e.IdUserState).HasDefaultValue(1).HasSentinel(667);
                b.HasOne(e => e.UserState).WithMany(e => e.Users).HasForeignKey(e => e.IdUserState);
            });

            modelBuilder.Entity<SomethingOfCategoryA>().Property<int>("CategoryId").HasDefaultValue(1);
            modelBuilder.Entity<SomethingOfCategoryB>().Property(e => e.CategoryId).HasDefaultValue(2);

            modelBuilder.Entity<CompositeKeyWith<int>>(b =>
            {
                b.Property(e => e.PrimaryGroup).HasDefaultValue(1).HasSentinel(1);
            });

            modelBuilder.Entity<CompositeKeyWith<bool>>(b =>
            {
                b.Property(e => e.PrimaryGroup).HasDefaultValue(true);
            });

            modelBuilder.Entity<CompositeKeyWith<bool?>>(b =>
            {
                b.Property(e => e.PrimaryGroup).HasDefaultValue(true);
            });
        }
    }
}

public class GraphUpdatesSnapshotTrixTest(GraphUpdatesSnapshotTrixTest.TestFixture fixture)
    : TrixGraphUpdatesTestBase<GraphUpdatesSnapshotTrixTest.TestFixture>(fixture)
{
    public class TestFixture : TrixGraphFixtureBase
    {
        protected override string StoreName => nameof(GraphUpdatesSnapshotTrixTest);
        public override bool AutoDetectChanges => true;
        protected override void OnModelCreating(ModelBuilder modelBuilder, DbContext context)
        {
            modelBuilder.HasChangeTrackingStrategy(ChangeTrackingStrategy.Snapshot);
            base.OnModelCreating(modelBuilder, context);
        }
    }
}

public class GraphUpdatesChangedTrixTest(GraphUpdatesChangedTrixTest.TestFixture fixture)
    : TrixGraphUpdatesTestBase<GraphUpdatesChangedTrixTest.TestFixture>(fixture)
{
    public class TestFixture : TrixGraphFixtureBase
    {
        protected override string StoreName => nameof(GraphUpdatesChangedTrixTest);
        public override bool AutoDetectChanges => false;
        protected override void OnModelCreating(ModelBuilder modelBuilder, DbContext context)
        {
            modelBuilder.HasChangeTrackingStrategy(ChangeTrackingStrategy.ChangedNotifications);
            base.OnModelCreating(modelBuilder, context);
        }
    }
}

public class GraphUpdatesChangingChangedTrixTest(GraphUpdatesChangingChangedTrixTest.TestFixture fixture)
    : TrixGraphUpdatesTestBase<GraphUpdatesChangingChangedTrixTest.TestFixture>(fixture)
{
    public class TestFixture : TrixGraphFixtureBase
    {
        protected override string StoreName => nameof(GraphUpdatesChangingChangedTrixTest);
        public override bool AutoDetectChanges => false;
        protected override void OnModelCreating(ModelBuilder modelBuilder, DbContext context)
        {
            modelBuilder.HasChangeTrackingStrategy(ChangeTrackingStrategy.ChangingAndChangedNotifications);
            base.OnModelCreating(modelBuilder, context);
        }
    }
}

public class GraphUpdatesFullWithOriginalsTrixTest(GraphUpdatesFullWithOriginalsTrixTest.TestFixture fixture)
    : TrixGraphUpdatesTestBase<GraphUpdatesFullWithOriginalsTrixTest.TestFixture>(fixture)
{
    public class TestFixture : TrixGraphFixtureBase
    {
        protected override string StoreName => nameof(GraphUpdatesFullWithOriginalsTrixTest);
        public override bool AutoDetectChanges => false;
        protected override void OnModelCreating(ModelBuilder modelBuilder, DbContext context)
        {
            modelBuilder.HasChangeTrackingStrategy(ChangeTrackingStrategy.ChangingAndChangedNotificationsWithOriginalValues);
            base.OnModelCreating(modelBuilder, context);
        }
    }
}

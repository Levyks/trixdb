// Generated from EF Core 10.0.4 type fixtures (MIT). See generate-type-suites.py.
namespace Microsoft.EntityFrameworkCore.Types.Miscellaneous {
public class BoolTypeTest(BoolTypeTest.BoolTypeFixture fixture) : RelationalTypeTestBase<bool, BoolTypeTest.BoolTypeFixture>(fixture)
{
    public class BoolTypeFixture : RelationalTypeFixtureBase<bool>
    {
        public override bool Value { get; } = true;
        public override bool OtherValue { get; } = false;

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Miscellaneous {
public class StringTypeTest(StringTypeTest.StringTypeFixture fixture) : RelationalTypeTestBase<string, StringTypeTest.StringTypeFixture>(fixture)
{
    public class StringTypeFixture : RelationalTypeFixtureBase<string>
    {
        public override string Value { get; } = "foo";
        public override string OtherValue { get; } = "bar";

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Miscellaneous {
public class GuidTypeTest(GuidTypeTest.GuidTypeFixture fixture) : RelationalTypeTestBase<Guid, GuidTypeTest.GuidTypeFixture>(fixture)
{
    public class GuidTypeFixture : RelationalTypeFixtureBase<Guid>
    {
        public override Guid Value { get; } = new("8f7331d6-cde9-44fb-8611-81fff686f280");
        public override Guid OtherValue { get; } = new("ae192c36-9004-49b2-b785-8be10d169627");

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Miscellaneous {
public class ByteArrayTypeTest(ByteArrayTypeTest.ByteArrayTypeFixture fixture) : RelationalTypeTestBase<byte[], ByteArrayTypeTest.ByteArrayTypeFixture>(fixture)
{
    public class ByteArrayTypeFixture : RelationalTypeFixtureBase<byte[]>
    {
        public override byte[] Value { get; } = [1, 2, 3];
        public override byte[] OtherValue { get; } = [4, 5, 6, 7];

        public override Func<byte[], byte[], bool> Comparer { get; } = (a, b) => a.SequenceEqual(b);

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Numeric {
public class ByteTypeTest(ByteTypeTest.ByteTypeFixture fixture) : RelationalTypeTestBase<byte, ByteTypeTest.ByteTypeFixture>(fixture)
{
    public class ByteTypeFixture : RelationalTypeFixtureBase<byte>
    {
        public override byte Value { get; } = byte.MinValue;
        public override byte OtherValue { get; } = byte.MaxValue;

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Numeric {
public class ShortTypeTest(ShortTypeTest.ShortTypeFixture fixture) : RelationalTypeTestBase<short, ShortTypeTest.ShortTypeFixture>(fixture)
{
    public class ShortTypeFixture : RelationalTypeFixtureBase<short>
    {
        public override short Value { get; } = short.MinValue;
        public override short OtherValue { get; } = short.MaxValue;

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Numeric {
public class IntTypeTest(IntTypeTest.IntTypeFixture fixture) : RelationalTypeTestBase<int, IntTypeTest.IntTypeFixture>(fixture)
{
    public class IntTypeFixture : RelationalTypeFixtureBase<int>
    {
        public override int Value { get; } = int.MinValue;
        public override int OtherValue { get; } = int.MaxValue;

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Numeric {
public class LongTypeTest(LongTypeTest.LongTypeFixture fixture) : RelationalTypeTestBase<long, LongTypeTest.LongTypeFixture>(fixture)
{
    public class LongTypeFixture : RelationalTypeFixtureBase<long>
    {
        public override long Value { get; } = long.MinValue;
        public override long OtherValue { get; } = long.MaxValue;

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Numeric {
public class DecimalTypeTest(DecimalTypeTest.DecimalTypeFixture fixture) : RelationalTypeTestBase<decimal, DecimalTypeTest.DecimalTypeFixture>(fixture)
{
    public class DecimalTypeFixture : RelationalTypeFixtureBase<decimal>
    {
        public override decimal Value { get; } = 30.5m;
        public override decimal OtherValue { get; } = 30m;

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Numeric {
public class DoubleTypeTest(DoubleTypeTest.DoubleTypeFixture fixture) : RelationalTypeTestBase<double, DoubleTypeTest.DoubleTypeFixture>(fixture)
{
    public class DoubleTypeFixture : RelationalTypeFixtureBase<double>
    {
        public override double Value { get; } = 30.5d;
        public override double OtherValue { get; } = 30d;

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Numeric {
public class FloatTypeTest(FloatTypeTest.FloatTypeFixture fixture) : RelationalTypeTestBase<float, FloatTypeTest.FloatTypeFixture>(fixture)
{
    public class FloatTypeFixture : RelationalTypeFixtureBase<float>
    {
        public override float Value { get; } = 30.5f;
        public override float OtherValue { get; } = 30f;

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Temporal {
public class DateTimeTypeTest(DateTimeTypeTest.DateTimeTypeFixture fixture) : RelationalTypeTestBase<DateTime, DateTimeTypeTest.DateTimeTypeFixture>(fixture)
{
    public class DateTimeTypeFixture : RelationalTypeFixtureBase<DateTime>
    {
        public override DateTime Value { get; } = new DateTime(2020, 1, 5, 12, 30, 45, DateTimeKind.Unspecified);
        public override DateTime OtherValue { get; } = new DateTime(2022, 5, 3, 0, 0, 0, DateTimeKind.Unspecified);

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Temporal {
public class DateTimeOffsetTypeTest(DateTimeOffsetTypeTest.DateTimeOffsetTypeFixture fixture) : RelationalTypeTestBase<DateTimeOffset, DateTimeOffsetTypeTest.DateTimeOffsetTypeFixture>(fixture)
{
    public class DateTimeOffsetTypeFixture : RelationalTypeFixtureBase<DateTimeOffset>
    {
        public override DateTimeOffset Value { get; } = new DateTimeOffset(2020, 1, 5, 12, 30, 45, TimeSpan.FromHours(2));
        public override DateTimeOffset OtherValue { get; } = new DateTimeOffset(2020, 1, 5, 12, 30, 45, TimeSpan.FromHours(3));

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Temporal {
public class DateOnlyTypeTest(DateOnlyTypeTest.DateTypeFixture fixture) : RelationalTypeTestBase<DateOnly, DateOnlyTypeTest.DateTypeFixture>(fixture)
{
    public class DateTypeFixture : RelationalTypeFixtureBase<DateOnly>
    {
        public override DateOnly Value { get; } = new DateOnly(2020, 1, 5);
        public override DateOnly OtherValue { get; } = new DateOnly(2022, 5, 3);

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Temporal {
public class TimeOnlyTypeTest(TimeOnlyTypeTest.TimeTypeFixture fixture) : RelationalTypeTestBase<TimeOnly, TimeOnlyTypeTest.TimeTypeFixture>(fixture)
{
    public class TimeTypeFixture : RelationalTypeFixtureBase<TimeOnly>
    {
        public override TimeOnly Value { get; } = new TimeOnly(12, 30, 45);
        public override TimeOnly OtherValue { get; } = new TimeOnly(14, 0, 0);

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}
namespace Microsoft.EntityFrameworkCore.Types.Temporal {
public class TimeSpanTypeTest(TimeSpanTypeTest.TimeSpanTypeFixture fixture) : RelationalTypeTestBase<TimeSpan, TimeSpanTypeTest.TimeSpanTypeFixture>(fixture)
{
    public class TimeSpanTypeFixture : RelationalTypeFixtureBase<TimeSpan>
    {
        public override TimeSpan Value { get; } = new TimeSpan(12, 30, 45);
        public override TimeSpan OtherValue { get; } = new TimeSpan(14, 0, 0);

        protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;
    }
}
}

using System.Data;
using System.Diagnostics.CodeAnalysis;
using System.Globalization;
using TrixDB.Native;

namespace TrixDB;

internal static class Values
{
    internal static SqlTypeTag? Tag(DbType type) => type switch
    {
        DbType.Object => null,
        DbType.Boolean => SqlTypeTag.Bool,
        DbType.Byte or DbType.SByte or DbType.Int16 or DbType.UInt16 or DbType.Int32 or DbType.UInt32 or DbType.Int64 => SqlTypeTag.Int64,
        DbType.UInt64 => SqlTypeTag.Unsigned,
        DbType.Decimal or DbType.VarNumeric or DbType.Currency => SqlTypeTag.Decimal,
        DbType.Double or DbType.Single => SqlTypeTag.Float64,
        DbType.String or DbType.AnsiString or DbType.StringFixedLength or DbType.AnsiStringFixedLength or DbType.Xml => SqlTypeTag.Varchar,
        DbType.Binary => SqlTypeTag.Bytes,
        DbType.Guid => SqlTypeTag.Uuid,
        DbType.Date => SqlTypeTag.DateOnly,
        DbType.DateTime or DbType.DateTime2 => SqlTypeTag.Timestamp,
        DbType.DateTimeOffset => SqlTypeTag.TimestampTz,
        DbType.Time => SqlTypeTag.Time,
        _ => throw new NotSupportedException($"Unsupported DbType {type}.")
    };
    private static long Micros(DateTime value) => checked((value.Ticks - DateTime.UnixEpoch.Ticks) / 10);
    internal static FfiParam Encode(TrixDbParameter p)
    {
        var hint = p.HasExplicitDbType ? Tag(p.DbType) : null;
        var value = p.Value;
        if (value is null) throw new InvalidOperationException("Parameter value is unset. Use DBNull.Value for SQL NULL.");
        if (value is Stream stream)
        {
            using var buffer = new MemoryStream();
            stream.CopyTo(buffer);
            value = buffer.ToArray();
        }
        FfiValue result = value switch
        {
            null or DBNull => new FfiValue.Null(),
            bool v => new FfiValue.Bool(v),
            byte or sbyte or short or ushort or int or uint or long => new FfiValue.Int64(Convert.ToInt64(value, CultureInfo.InvariantCulture)),
            ulong v => new FfiValue.Decimal(v.ToString(CultureInfo.InvariantCulture)),
            float or double => new FfiValue.Float64(Convert.ToDouble(value, CultureInfo.InvariantCulture)),
            decimal v => new FfiValue.Decimal(v.ToString(CultureInfo.InvariantCulture)),
            string v => new FfiValue.Varchar(v),
            byte[] v => new FfiValue.Bytes(v),
            Guid v => new FfiValue.Uuid(v.ToByteArray(bigEndian: true)),
            DateTime v => new FfiValue.Timestamp(Micros(v)),
            DateOnly v => new FfiValue.Timestamp(Micros(v.ToDateTime(TimeOnly.MinValue))),
            DateTimeOffset v => new FfiValue.TimestampTz(Micros(v.UtcDateTime), checked((short)v.Offset.TotalMinutes)),
            TimeOnly v => new FfiValue.Time(v.Ticks / 10),
            TimeSpan v when p.HasExplicitDbType && p.DbType == DbType.Time => new FfiValue.Time(v.Ticks / 10),
            TimeSpan v => new FfiValue.IntervalDs(v.Ticks / 10),
            _ => throw new NotSupportedException($"Unsupported parameter type {value.GetType()}.")
        };
        return new FfiParam(result, hint);
    }
    internal static object Decode(FfiValue value) => value switch
    {
        FfiValue.Null => DBNull.Value,
        FfiValue.Bool v => v.Value,
        FfiValue.Int64 v => v.Value,
        FfiValue.Float64 v => v.Value,
        FfiValue.Decimal v => decimal.Parse(v.Text, NumberStyles.Float, CultureInfo.InvariantCulture),
        FfiValue.Varchar v => v.Value,
        FfiValue.Bytes v => v.Value,
        FfiValue.Uuid v => new Guid(v.Value, bigEndian: true),
        FfiValue.Timestamp v => DateTime.UnixEpoch.AddTicks(checked(v.Micros * 10)),
        FfiValue.TimestampTz v => new DateTimeOffset(DateTime.UnixEpoch.AddTicks(checked(v.UtcMicros * 10))).ToOffset(TimeSpan.FromMinutes(v.OffsetMinutes)),
        FfiValue.Time v => TimeSpan.FromTicks(checked(v.Micros * 10)),
        FfiValue.IntervalDs v => TimeSpan.FromTicks(checked(v.Micros * 10)),
        FfiValue.IntervalYm v => new TrixDbYearMonthInterval(v.Months),
        _ => throw new NotSupportedException($"Unsupported native value {value.GetType()}.")
    };
    [return: DynamicallyAccessedMembers(DynamicallyAccessedMemberTypes.PublicProperties | DynamicallyAccessedMemberTypes.PublicFields)]
    internal static Type ClrType(SqlTypeTag tag) => tag switch
    {
        SqlTypeTag.Bool => typeof(bool),
        SqlTypeTag.Int64 => typeof(long),
        SqlTypeTag.Unsigned => typeof(ulong),
        SqlTypeTag.Decimal => typeof(decimal),
        SqlTypeTag.Float64 => typeof(double),
        SqlTypeTag.Bytes or SqlTypeTag.Blob => typeof(byte[]),
        SqlTypeTag.Uuid => typeof(Guid),
        SqlTypeTag.Date or SqlTypeTag.DateOnly or SqlTypeTag.Timestamp or SqlTypeTag.TimestampLtz => typeof(DateTime),
        SqlTypeTag.TimestampTz => typeof(DateTimeOffset),
        SqlTypeTag.Time or SqlTypeTag.IntervalDs => typeof(TimeSpan),
        SqlTypeTag.IntervalYm => typeof(TrixDbYearMonthInterval),
        _ => typeof(string)
    };
}

public readonly record struct TrixDbYearMonthInterval(int Months);

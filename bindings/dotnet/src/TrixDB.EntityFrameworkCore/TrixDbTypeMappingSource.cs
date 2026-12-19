using System.Data;
using Microsoft.EntityFrameworkCore.Storage;
using TrixDB;

namespace TrixDB.EntityFrameworkCore;

public sealed class TrixDbTypeMappingSource(
    TypeMappingSourceDependencies dependencies, RelationalTypeMappingSourceDependencies relationalDependencies,
    TrixDbSingletonOptions options)
    : RelationalTypeMappingSource(dependencies, relationalDependencies)
{
    protected override RelationalTypeMapping? FindMapping(in RelationalTypeMappingInfo info)
    {
        var oracle = options.Dialect == TrixDbDialect.Oracle;
        var type = info.ClrType;
        var store = info.StoreTypeName;
        var size = info.Size ?? 255;
        RelationalTypeMapping? mapping =
            type == typeof(JsonTypePlaceholder) ? new TrixDbJsonTypeMapping(oracle ? "CLOB" : "JSON") :
            type == typeof(string) ? new StringTypeMapping(oracle ? $"VARCHAR2({size})" : $"VARCHAR({size})", DbType.String, true, size) :
            type == typeof(int) ? new IntTypeMapping(oracle ? "NUMBER(10)" : "INT", DbType.Int32) :
            type == typeof(long) ? new LongTypeMapping(oracle ? "NUMBER(19)" : "BIGINT", DbType.Int64) :
            type == typeof(short) ? new ShortTypeMapping(oracle ? "NUMBER(5)" : "SMALLINT", DbType.Int16) :
            type == typeof(bool) ? (RelationalTypeMapping)new LongTypeMapping(oracle ? "NUMBER(1)" : "TINYINT(1)", DbType.Int64).WithComposedConverter(new Microsoft.EntityFrameworkCore.Storage.ValueConversion.BoolToZeroOneConverter<long>()) :
            type == typeof(decimal) ? new DecimalTypeMapping($"{(oracle ? "NUMBER" : "DECIMAL")}({info.Precision ?? 18},{info.Scale ?? 2})", DbType.Decimal, info.Precision ?? 18, info.Scale ?? 2) :
            type == typeof(double) ? new DoubleTypeMapping(oracle ? "BINARY_DOUBLE" : "DOUBLE", DbType.Double) :
            type == typeof(float) ? new FloatTypeMapping(oracle ? "BINARY_FLOAT" : "FLOAT", DbType.Single) :
            type == typeof(DateTime) ? new DateTimeTypeMapping(oracle ? "TIMESTAMP" : "DATETIME(6)", DbType.DateTime) :
            type == typeof(byte[]) ? new ByteArrayTypeMapping(oracle ? "BLOB" : "BLOB", DbType.Binary, info.Size) : null;
        if (mapping == null && type == null && store != null)
        {
            var name = store.Split('(')[0].Trim().ToUpperInvariant();
            var precision = info.Precision;
            var scale = info.Scale;
            if (name == "NUMBER" && precision is > 0 && (scale ?? 0) == 0)
                mapping = precision <= 10 ? new IntTypeMapping(store, DbType.Int32)
                    : precision <= 19 ? new LongTypeMapping(store, DbType.Int64) : new DecimalTypeMapping(store, DbType.Decimal);
            mapping ??= name switch
            {
                "VARCHAR" or "VARCHAR2" or "CHAR" or "TEXT" or "CLOB" => new StringTypeMapping(store, DbType.String),
                "INT" or "INTEGER" => new IntTypeMapping(store, DbType.Int32),
                "BIGINT" => new LongTypeMapping(store, DbType.Int64),
                "NUMBER" or "DECIMAL" => new DecimalTypeMapping(store, DbType.Decimal),
                "BLOB" => new ByteArrayTypeMapping(store, DbType.Binary),
                "TIMESTAMP" or "DATETIME" => new DateTimeTypeMapping(store, DbType.DateTime),
                _ => null
            };
        }
        return store != null && mapping != null ? mapping.WithStoreTypeAndSize(store, info.Size) : mapping;
    }
}




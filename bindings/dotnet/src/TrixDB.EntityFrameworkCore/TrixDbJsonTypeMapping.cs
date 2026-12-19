using System.Data;
using System.Data.Common;
using System.Linq.Expressions;
using System.Reflection;
using System.Text;
using Microsoft.EntityFrameworkCore.Storage;

namespace TrixDB.EntityFrameworkCore;

// EF reads structural JSON as a UTF-8 stream. The driver exposes its text as a string.
public sealed class TrixDbJsonTypeMapping : JsonTypeMapping
{
    public TrixDbJsonTypeMapping(string storeType) : base(storeType, typeof(JsonTypePlaceholder), System.Data.DbType.String) { }
    private TrixDbJsonTypeMapping(RelationalTypeMappingParameters parameters) : base(parameters) { }
    public override MethodInfo GetDataReaderMethod() => typeof(DbDataReader).GetMethod(nameof(DbDataReader.GetString), [typeof(int)])!;
    public override Expression CustomizeDataReaderExpression(Expression expression)
        => Expression.New(typeof(MemoryStream).GetConstructor([typeof(byte[])])!,
            Expression.Call(Expression.Property(null, typeof(Encoding), nameof(Encoding.UTF8)),
                typeof(Encoding).GetMethod(nameof(Encoding.GetBytes), [typeof(string)])!, expression));
    protected override string GenerateNonNullSqlLiteral(object value) => "'" + ((string)value).Replace("'", "''") + "'";
    protected override RelationalTypeMapping Clone(RelationalTypeMappingParameters parameters) => new TrixDbJsonTypeMapping(parameters);
}


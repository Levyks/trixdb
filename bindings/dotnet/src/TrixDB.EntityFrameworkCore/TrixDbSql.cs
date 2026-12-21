using System.Linq.Expressions;
using Microsoft.EntityFrameworkCore.Infrastructure;
using Microsoft.EntityFrameworkCore.Query;
using Microsoft.EntityFrameworkCore.Query.SqlExpressions;
using Microsoft.EntityFrameworkCore.Storage;
using TrixDB;

namespace TrixDB.EntityFrameworkCore;

public sealed class TrixDbSqlGenerationHelper(
    RelationalSqlGenerationHelperDependencies dependencies, TrixDbSingletonOptions options)
    : RelationalSqlGenerationHelper(dependencies)
{
    public override string GenerateParameterNamePlaceholder(string name) => TrixDbSql.ParameterPlaceholder(options.Dialect, name);
    public override void GenerateParameterNamePlaceholder(System.Text.StringBuilder builder, string name)
        => builder.Append(GenerateParameterNamePlaceholder(name));
    public override string DelimitIdentifier(string identifier) => TrixDbSql.DelimitIdentifier(options.Dialect, identifier);
    public override void DelimitIdentifier(System.Text.StringBuilder builder, string identifier)
        => builder.Append(DelimitIdentifier(identifier));
    public override string DelimitIdentifier(string name, string? schema)
        => schema == null ? DelimitIdentifier(name) : DelimitIdentifier(schema) + "." + DelimitIdentifier(name);
    public override void DelimitIdentifier(System.Text.StringBuilder builder, string name, string? schema)
        => builder.Append(DelimitIdentifier(name, schema));
}

public sealed class TrixDbQuerySqlGeneratorFactory(
    QuerySqlGeneratorDependencies dependencies, TrixDbSingletonOptions options) : IQuerySqlGeneratorFactory
{
    public QuerySqlGenerator Create() => new TrixDbQuerySqlGenerator(dependencies, options);
}

public sealed class TrixDbQuerySqlGenerator(QuerySqlGeneratorDependencies dependencies, TrixDbSingletonOptions options)
    : QuerySqlGenerator(dependencies)
{
    private int parameterOrdinal;
    protected override Expression VisitProjection(ProjectionExpression projection)
    {
        // The engine returns a native Boolean for predicates. Boolean mappings
        // use a numeric provider value for both dialects, so project predicates
        // through CASE while preserving SQL's unknown result.
        var expression = projection.Expression;
        if (expression.Type != typeof(bool) ||
            expression is not (ExistsExpression or InExpression or LikeExpression or SqlBinaryExpression or
                SqlUnaryExpression { OperatorType: ExpressionType.Not or ExpressionType.Equal or ExpressionType.NotEqual }))
            return base.VisitProjection(projection);

        Sql.Append("CASE WHEN ");
        Visit(expression);
        if (expression is ExistsExpression)
            Sql.Append(" THEN 1 ELSE 0 END");
        else
        {
            Sql.Append(" THEN 1 WHEN NOT (");
            Visit(expression);
            Sql.Append(") THEN 0 ELSE NULL END");
        }
        if (projection.Alias.Length != 0)
            Sql.Append(" AS ").Append(Dependencies.SqlGenerationHelper.DelimitIdentifier(projection.Alias));
        return projection;
    }

    protected override Expression VisitSqlParameter(SqlParameterExpression parameter)
    {
        if (options.Dialect != TrixDbDialect.MySql) return base.VisitSqlParameter(parameter);
        // MySQL placeholders are positional. Register each occurrence in SQL order,
        // including repeated references to the same EF query parameter.
        Sql.AddParameter(parameter.InvariantName, "p" + parameterOrdinal++, parameter.TypeMapping!, parameter.IsNullable);
        Sql.Append("?");
        return parameter;
    }
    protected override string AliasSeparator => options.Dialect == TrixDbDialect.Oracle ? " " : " AS ";
    protected override void GenerateLimitOffset(SelectExpression selectExpression)
    {
        if (options.Dialect == TrixDbDialect.Oracle)
        {
            if (selectExpression.Offset != null)
            {
                Sql.AppendLine().Append("OFFSET ");
                Visit(selectExpression.Offset);
                Sql.Append(" ROWS");
            }
            if (selectExpression.Limit != null)
            {
                Sql.AppendLine().Append("FETCH NEXT ");
                Visit(selectExpression.Limit);
                Sql.Append(" ROWS ONLY");
            }
        }
        else if (selectExpression.Limit != null || selectExpression.Offset != null)
        {
            Sql.AppendLine().Append("LIMIT ");
            if (selectExpression.Limit != null) Visit(selectExpression.Limit);
            else Sql.Append("18446744073709551615");
            if (selectExpression.Offset != null)
            {
                Sql.Append(" OFFSET ");
                Visit(selectExpression.Offset);
            }
        }
    }

    protected override Expression VisitSqlBinary(SqlBinaryExpression expression)
    {
        if (options.Dialect == TrixDbDialect.MySql && expression.OperatorType == ExpressionType.Add && expression.Type == typeof(string))
        {
            Sql.Append("CONCAT(");
            Visit(expression.Left);
            Sql.Append(", ");
            Visit(expression.Right);
            Sql.Append(")");
            return expression;
        }
        return base.VisitSqlBinary(expression);
    }

    protected override Expression VisitJsonScalar(JsonScalarExpression expression)
    {
        if (expression.Path.Count == 0)
        {
            Visit(expression.Json);
            return expression;
        }

        // Oracle requires a literal JSON path. MySQL also accepts expressions for
        // paths, but dynamic array access needs a separate translation.
        var path = new System.Text.StringBuilder("$");
        foreach (var segment in expression.Path)
        {
            if (segment.PropertyName is { } name)
                path.Append('.').Append(System.Text.Json.JsonSerializer.Serialize(name));
            else if (segment.ArrayIndex is SqlConstantExpression { Value: not null } index)
                path.Append('[').Append(Convert.ToString(index.Value, System.Globalization.CultureInfo.InvariantCulture)).Append(']');
            else
                throw new NotSupportedException("Dynamic JSON array paths are not supported.");
        }
        var structural = expression.TypeMapping is TrixDbJsonTypeMapping || expression.TypeMapping?.ElementTypeMapping != null;
        var cast = !structural && expression.TypeMapping is not StringTypeMapping;
        if (cast) Sql.Append("CAST(");
        if (options.Dialect == TrixDbDialect.MySql)
            Sql.Append(structural ? "JSON_EXTRACT(" : "JSON_UNQUOTE(JSON_EXTRACT(");
        else
            Sql.Append(structural ? "JSON_QUERY(" : "JSON_VALUE(");
        Visit(expression.Json);
        Sql.Append(", '").Append(path.ToString().Replace("'", "''")).Append("')");
        if (options.Dialect == TrixDbDialect.MySql && !structural) Sql.Append(")");
        if (cast)
        {
            var type = Nullable.GetUnderlyingType(expression.Type) ?? expression.Type;
            var store = options.Dialect == TrixDbDialect.MySql && (type == typeof(int) || type == typeof(long) || type == typeof(short) || type == typeof(bool))
                ? "SIGNED" : expression.TypeMapping!.StoreType;
            Sql.Append(" AS ").Append(store).Append(")");
        }
        return expression;
    }
    protected override string GetOperator(SqlBinaryExpression binaryExpression)
        => binaryExpression.OperatorType == ExpressionType.Add && binaryExpression.Type == typeof(string)
            ? " || " : base.GetOperator(binaryExpression);
}






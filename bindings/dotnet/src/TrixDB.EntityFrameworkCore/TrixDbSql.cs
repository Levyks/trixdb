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
    protected override string GetOperator(SqlBinaryExpression binaryExpression)
        => binaryExpression.OperatorType == ExpressionType.Add && binaryExpression.Type == typeof(string)
            ? " || " : base.GetOperator(binaryExpression);
}






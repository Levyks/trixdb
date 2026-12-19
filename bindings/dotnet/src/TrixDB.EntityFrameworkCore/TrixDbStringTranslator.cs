using System.Reflection;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.EntityFrameworkCore.Query;
using Microsoft.EntityFrameworkCore.Query.SqlExpressions;

namespace TrixDB.EntityFrameworkCore;

public sealed class TrixDbMethodCallTranslatorPlugin : IMethodCallTranslatorPlugin
{
    public TrixDbMethodCallTranslatorPlugin(ISqlExpressionFactory sql)
        => Translators = [new TrixDbStringTranslator(sql)];
    public IEnumerable<IMethodCallTranslator> Translators { get; }
}

internal sealed class TrixDbStringTranslator(ISqlExpressionFactory sql) : IMethodCallTranslator
{
    public SqlExpression? Translate(SqlExpression? instance, MethodInfo method,
        IReadOnlyList<SqlExpression> arguments, IDiagnosticsLogger<DbLoggerCategory.Query> logger)
    {
        if (instance?.Type != typeof(string) || method.DeclaringType != typeof(string)) return null;
        if (arguments.Count == 0 && method.Name is nameof(string.ToUpper) or nameof(string.ToLower) or nameof(string.Trim))
        {
            var function = method.Name == nameof(string.ToUpper) ? "UPPER" :
                method.Name == nameof(string.ToLower) ? "LOWER" : "TRIM";
            return sql.Function(function, [instance], nullable: true, argumentsPropagateNullability: [true],
                typeof(string), instance.TypeMapping);
        }
        if (arguments.Count == 1 && arguments[0].Type == typeof(string)
            && method.Name is nameof(string.Contains) or nameof(string.StartsWith))
        {
            var position = sql.Function("INSTR", [instance, arguments[0]], nullable: true,
                argumentsPropagateNullability: [true, true], typeof(int));
            return method.Name == nameof(string.Contains) ? sql.GreaterThan(position, sql.Constant(0))
                : sql.Equal(position, sql.Constant(1));
        }
        return null;
    }
}

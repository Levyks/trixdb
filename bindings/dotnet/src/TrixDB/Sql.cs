namespace TrixDB;

public static class TrixDbSql
{
    public static string DelimitIdentifier(TrixDbDialect dialect, string identifier)
    {
        ArgumentNullException.ThrowIfNull(identifier);
        string quote = dialect switch
        {
            TrixDbDialect.MySql => "`",
            TrixDbDialect.Oracle => "\"",
            _ => throw new ArgumentOutOfRangeException(nameof(dialect))
        };
        return quote + identifier.Replace(quote, quote + quote, StringComparison.Ordinal) + quote;
    }
    public static string ParameterPlaceholder(TrixDbDialect dialect, string name) => dialect switch
    {
        TrixDbDialect.MySql => "?",
        TrixDbDialect.Oracle => ":" + name,
        _ => throw new ArgumentOutOfRangeException(nameof(dialect))
    };
}

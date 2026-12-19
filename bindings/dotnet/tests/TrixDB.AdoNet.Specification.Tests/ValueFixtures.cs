using System.Data;
using System.Globalization;
using AdoNet.Specification.Tests;
using TrixDB;

namespace TrixDB.AdoNet.Specification.Tests;

public abstract class ValueFixture : TrixFixture, ISelectValueFixture, IDeleteFixture
{
    private readonly Dictionary<DbType, string> columns = new()
    {
        [DbType.Binary] = "binary_value", [DbType.String] = "string_value", [DbType.Int64] = "long_value",
        [DbType.Double] = "double_value", [DbType.Decimal] = "decimal_value", [DbType.Boolean] = "bool_value",
        [DbType.Single] = "single_value", [DbType.Guid] = "guid_value", [DbType.Date] = "date_value",
        [DbType.DateTime] = "timestamp_value"
    };
    protected ValueFixture(TrixDbDialect dialect) : base(dialect)
    {
        if (dialect == TrixDbDialect.MySql)
        {
            columns.Add(DbType.UInt64, "unsigned_value");
            columns.Add(DbType.Time, "time_value");
        }
        else columns.Add(DbType.DateTimeOffset, "zone_value");
        using var connection = Factory.CreateConnection()!;
        connection.ConnectionString = ConnectionString;
        connection.Open();
        using var command = connection.CreateCommand();
        string integer = dialect == TrixDbDialect.Oracle ? "NUMBER(19)" : "BIGINT";
        string floating = dialect == TrixDbDialect.Oracle ? "BINARY_DOUBLE" : "DOUBLE";
        string numeric = dialect == TrixDbDialect.Oracle ? "NUMBER(38,15)" : "DECIMAL(38,15)";
        string extra = dialect == TrixDbDialect.MySql ? ", unsigned_value BIGINT UNSIGNED, time_value TIME(3)" : ", zone_value TIMESTAMP WITH TIME ZONE";
        string single = dialect == TrixDbDialect.MySql ? "FLOAT" : "BINARY_FLOAT";
        command.CommandText = $"CREATE TABLE select_value (id INTEGER PRIMARY KEY, binary_value BLOB, string_value VARCHAR(100), long_value {integer}, double_value {floating}, decimal_value {numeric}, bool_value BOOLEAN, single_value {single}, guid_value UUID, date_value DATE, timestamp_value TIMESTAMP(3){extra})";
        command.ExecuteNonQuery();
        for (int i = 0; i < 8; i++)
        {
            object?[] first = i switch
            {
                0 => [null, null, null, null, null],
                1 => [Array.Empty<byte>(), "", null, null, null],
                2 => [new byte[] { 0 }, "0", 0L, 0d, 0m],
                3 => [new byte[] { 1 }, "1", 1L, 1d, 1m],
                4 => [null, null, long.MinValue, 2.23e-308, 0.000000000000001m],
                5 => [null, null, long.MaxValue, 1.79e308, 99999999999999999999.999999999999999m],
                6 => [new byte[] { 0x7e, 0x57 }, null, null, null, null],
                _ => [new byte[] { 1, 2, 3, 4 }, null, null, null, null]
            };
            DateTime date = i switch
            {
                3 => new DateTime(1111, 11, 11), 5 => new DateTime(9999, 12, 31, 23, 59, 59, 999),
                _ => DateTime.MinValue
            };
            Guid guid = i switch
            {
                3 => Guid.Parse("11111111-1111-1111-1111-111111111111"),
                4 => Guid.Parse("33221100-5544-7766-9988-aabbccddeeff"),
                5 => Guid.Parse("ccddeeff-aabb-8899-7766-554433221100"), _ => Guid.Empty
            };
            bool present = i is >= 2 and <= 5;
            var values = first.ToList();
            values.Add(present ? i != 2 : null);
            values.Add(present ? i switch { 2 => 0f, 3 => 1f, 4 => 1.18e-38f, _ => 3.40e38f } : null);
            values.Add(present ? guid : null);
            values.Add(present ? date.Date : null);
            values.Add(present ? (i == 3 ? new DateTime(1111, 11, 11, 11, 11, 11, 111) : date) : null);
            if (dialect == TrixDbDialect.MySql)
            {
                values.Add(present ? i == 5 ? ulong.MaxValue : i == 3 ? 1UL : 0UL : null);
                values.Add(present ? i switch { 3 => new TimeSpan(0, 11, 11, 11, 111),
                    4 => -new TimeSpan(838, 59, 59), 5 => new TimeSpan(838, 59, 59), _ => TimeSpan.Zero } : null);
            }
            else values.Add(present ? i == 3 ? new DateTimeOffset(1111, 11, 11, 11, 11, 11, 111, new TimeSpan(11, 11, 0))
                : i == 5 ? new DateTimeOffset(9999, 12, 31, 23, 59, 59, 999, TimeSpan.FromHours(14))
                : new DateTimeOffset(date, TimeSpan.Zero) : null);
            command.Parameters.Clear();
            var markers = new List<string>();
            for (int j = 0; j < values.Count; j++)
            {
                var p = command.CreateParameter();
                p.ParameterName = "p" + j.ToString(CultureInfo.InvariantCulture);
                p.Value = values[j] ?? DBNull.Value;
                if (values[j] is TimeSpan) p.DbType = DbType.Time;
                command.Parameters.Add(p);
                markers.Add(dialect == TrixDbDialect.Oracle ? ":" + p.ParameterName : "?");
            }
            command.CommandText = $"INSERT INTO select_value VALUES ({i}, {string.Join(", ", markers)})";
            command.ExecuteNonQuery();
        }
    }
    public IReadOnlyCollection<DbType> SupportedDbTypes => columns.Keys;
    public Type NullValueExceptionType => typeof(InvalidCastException);
    public string SelectNoRows => "SELECT * FROM select_value WHERE 1 = 0";
    public string DeleteNoRows => "DELETE FROM select_value WHERE 1 = 0";
    public string CreateSelectSql(DbType type, ValueKind kind)
    {
        string column = columns[type];
        return $"SELECT {column} FROM select_value WHERE id = {(int)kind}";
    }
    public string CreateSelectSql(byte[] value)
    {
        int id = value.SequenceEqual(new byte[] { 0x7e, 0x57 }) ? 6
            : value.SequenceEqual(new byte[] { 1, 2, 3, 4 }) ? 7 : throw new ArgumentException("Unexpected fixture value.");
        return $"SELECT binary_value FROM select_value WHERE id = {id}";
    }
}

public sealed class MySqlValues() : ValueFixture(TrixDbDialect.MySql);
public sealed class OracleValues() : ValueFixture(TrixDbDialect.Oracle);
public sealed class MySqlReaders(MySqlValues f) : DataReaderTestBase<MySqlValues>(f);
public sealed class OracleReaders(OracleValues f) : DataReaderTestBase<OracleValues>(f);
public sealed class MySqlConversions(MySqlValues f) : GetValueConversionTestBase<MySqlValues>(f);
public sealed class OracleConversions(OracleValues f) : GetValueConversionTestBase<OracleValues>(f);

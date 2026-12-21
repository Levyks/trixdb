using System.Collections;
using System.Data;
using System.Data.Common;
using System.Diagnostics.CodeAnalysis;
using System.Globalization;
using TrixDB.Native;

namespace TrixDB;

public sealed class TrixDbDataReader : DbDataReader
{
    private readonly ColumnDescriptor[] columns;
    private TrixCursor? cursor;
    private readonly CommandBehavior behavior;
    private readonly TrixDbConnection connection;
    private readonly int affected;
    private readonly TrixDbCommand.ExecutionScope? scope;
    private PackedRows batch;
    private bool eof;
    private int index = -1;
    private bool closed, hasRows, started, current;
    internal TrixDbDataReader(ColumnDescriptor[] columns, TrixCursor? cursor, CommandBehavior behavior,
        TrixDbConnection connection, int affected, TrixDbCommand.ExecutionScope? scope = null)
    {
        this.columns = columns; this.cursor = cursor; this.behavior = behavior;
        this.connection = connection; this.affected = affected; this.scope = scope;
        eof = cursor is null;
    }
    private void Fill()
    {
        if (closed) throw new InvalidOperationException("Reader is closed.");
        if (cursor is null || eof) return;
        try { batch = new PackedRows(cursor.FetchPacked(256, 1024 * 1024, null)); index = -1; }
        catch (TrixErrorException e) { throw scope?.Map(e) ?? TrixDbException.From(e); }
        if (batch.Rows > 0 && batch.Columns != columns.Length) throw new InvalidOperationException("Packed column count mismatch.");
        eof = batch.Eof;
        if (batch.Rows == 0 && !eof) throw new InvalidOperationException("Native fetch made no progress.");
        hasRows |= batch.Rows > 0;
    }
    public override bool Read()
    {
        if (closed) throw new InvalidOperationException("Reader is closed.");
        if (started && behavior.HasFlag(CommandBehavior.SingleRow)) { current = false; return false; }
        started = true;
        if (index + 1 >= batch.Rows && !eof) Fill();
        current = ++index < batch.Rows;
        return current;
    }
    public override Task<bool> ReadAsync(CancellationToken cancellationToken) =>
        Task.Run(() =>
        {
            cancellationToken.ThrowIfCancellationRequested();
            using var registration = cancellationToken.Register(() => scope?.Cancel());
            try { return Read(); }
            catch when (cancellationToken.IsCancellationRequested) { throw new OperationCanceledException(cancellationToken); }
        }, CancellationToken.None);
    public override bool HasRows
    {
        get { if (!started && batch.Rows == 0 && !eof) Fill(); return hasRows; }
    }
    private void EnsureOpen() { if (closed) throw new InvalidOperationException("Reader is closed."); }
    private ColumnDescriptor Column(int ordinal)
    {
        EnsureOpen();
        if (columns.Length == 0) throw new InvalidOperationException("The result has no columns.");
        return columns[ordinal];
    }
    public override int FieldCount { get { EnsureOpen(); return columns.Length; } }
    public override int Depth => 0;
    public override bool IsClosed => closed;
    public override int RecordsAffected => affected;
    public override bool NextResult() { EnsureOpen(); return false; }
    public override string GetName(int ordinal) => Column(ordinal).Name;
    public override int GetOrdinal(string name)
    {
        EnsureOpen();
        for (int i = 0; i < columns.Length; i++) if (columns[i].Name == name) return i;
        for (int i = 0; i < columns.Length; i++)
            if (string.Equals(columns[i].Name, name, StringComparison.OrdinalIgnoreCase)) return i;
        throw new IndexOutOfRangeException(name);
    }
    [return: DynamicallyAccessedMembers(DynamicallyAccessedMemberTypes.PublicProperties | DynamicallyAccessedMemberTypes.PublicFields)]
    public override Type GetFieldType(int ordinal) => Values.ClrType(Column(ordinal).TypeTag);
    public override string GetDataTypeName(int ordinal) => Column(ordinal).TypeTag.ToString();
    public override object GetValue(int ordinal)
    {
        if (!current || closed) throw new InvalidOperationException("Reader is not on a row.");
        _ = Column(ordinal);
        object value = batch.Value(index, ordinal);
        if (value is DBNull) return value;
        return columns[ordinal].TypeTag switch
        {
            TrixDB.Native.SqlTypeTag.Unsigned => Convert.ToUInt64(value, CultureInfo.InvariantCulture),
            TrixDB.Native.SqlTypeTag.Decimal => Convert.ToDecimal(value, CultureInfo.InvariantCulture),
            _ => value
        };
    }
    public override int GetValues(object[] values)
    {
        ArgumentNullException.ThrowIfNull(values);
        int n = Math.Min(values.Length, FieldCount);
        for (int i = 0; i < n; i++) values[i] = GetValue(i);
        return n;
    }
    public override object this[int ordinal] => GetValue(ordinal);
    public override object this[string name] => GetValue(GetOrdinal(name));
    public override bool IsDBNull(int ordinal) => GetValue(ordinal) is DBNull;
    private object Number(int ordinal)
    {
        object value = GetValue(ordinal);
        return value is long or ulong or decimal or double or float or int or short or byte or sbyte or ushort or uint
            ? value : throw new InvalidCastException("Column is not numeric.");
    }
    public override bool GetBoolean(int ordinal) => GetValue(ordinal) is bool b ? b : throw new InvalidCastException();
    public override byte GetByte(int ordinal) => Convert.ToByte(Number(ordinal), CultureInfo.InvariantCulture);
    public override short GetInt16(int ordinal) => Convert.ToInt16(Number(ordinal), CultureInfo.InvariantCulture);
    private bool TryInt64(int ordinal, out long value)
    {
        if (!current || closed) throw new InvalidOperationException("Reader is not on a row.");
        // Other column types may require unsigned or decimal conversion in GetValue.
        if (Column(ordinal).TypeTag == SqlTypeTag.Int64 &&
            batch.TryInt64(index, ordinal, out value))
        {
            return true;
        }
        value = default;
        return false;
    }
    public override int GetInt32(int ordinal) => TryInt64(ordinal, out long value)
        ? checked((int)value) : Convert.ToInt32(Number(ordinal), CultureInfo.InvariantCulture);
    public override long GetInt64(int ordinal) => TryInt64(ordinal, out long value)
        ? value : Convert.ToInt64(Number(ordinal), CultureInfo.InvariantCulture);
    public override float GetFloat(int ordinal) => Convert.ToSingle(Number(ordinal), CultureInfo.InvariantCulture);
    public override double GetDouble(int ordinal) => Convert.ToDouble(Number(ordinal), CultureInfo.InvariantCulture);
    public override decimal GetDecimal(int ordinal) => Number(ordinal) is double or float
        ? throw new InvalidCastException() : Convert.ToDecimal(Number(ordinal), CultureInfo.InvariantCulture);
    public override string GetString(int ordinal) => (string)GetValue(ordinal);
    public override char GetChar(int ordinal) => GetString(ordinal)[0];
    public override Guid GetGuid(int ordinal) => (Guid)GetValue(ordinal);
    public override DateTime GetDateTime(int ordinal) => (DateTime)GetValue(ordinal);
    public override Stream GetStream(int ordinal) => GetValue(ordinal) is byte[] b ? new MemoryStream(b, writable: false) : throw new InvalidCastException();
    public override TextReader GetTextReader(int ordinal) => GetValue(ordinal) is string s ? new StringReader(s) : throw new InvalidCastException();
    public override T GetFieldValue<T>(int ordinal)
    {
        if (typeof(T) == typeof(Stream)) return (T)(object)GetStream(ordinal);
        if (typeof(T) == typeof(TextReader)) return (T)(object)GetTextReader(ordinal);
        if (typeof(T) == typeof(bool)) return (T)(object)GetBoolean(ordinal);
        if (typeof(T) == typeof(byte)) return (T)(object)GetByte(ordinal);
        if (typeof(T) == typeof(short)) return (T)(object)GetInt16(ordinal);
        if (typeof(T) == typeof(int)) return (T)(object)GetInt32(ordinal);
        if (typeof(T) == typeof(long)) return (T)(object)GetInt64(ordinal);
        if (typeof(T) == typeof(float)) return (T)(object)GetFloat(ordinal);
        if (typeof(T) == typeof(double)) return (T)(object)GetDouble(ordinal);
        if (typeof(T) == typeof(decimal)) return (T)(object)GetDecimal(ordinal);
        if (typeof(T) == typeof(char)) return (T)(object)GetChar(ordinal);
        return (T)GetValue(ordinal);
    }
    public override long GetBytes(int ordinal, long dataOffset, byte[]? buffer, int bufferOffset, int length) =>
        Copy((byte[])GetValue(ordinal), dataOffset, buffer, bufferOffset, length);
    public override long GetChars(int ordinal, long dataOffset, char[]? buffer, int bufferOffset, int length) =>
        Copy(GetString(ordinal).ToCharArray(), dataOffset, buffer, bufferOffset, length);
    private static long Copy<T>(T[] source, long offset, T[]? buffer, int dest, int length)
    {
        if (buffer is null) return source.LongLength;
        ArgumentOutOfRangeException.ThrowIfNegative(offset);
        ArgumentOutOfRangeException.ThrowIfNegative(dest);
        ArgumentOutOfRangeException.ThrowIfNegative(length);
        if (dest > buffer.Length || length > buffer.Length - dest) throw new ArgumentOutOfRangeException(nameof(length));
        if (offset >= source.LongLength) return 0;
        int n = Math.Min(length, source.Length - (int)offset);
        Array.Copy(source, offset, buffer, dest, n);
        return n;
    }
    public override DataTable GetSchemaTable()
    {
        EnsureOpen();
        if (columns.Length == 0) return null!;
        var table = new DataTable("SchemaTable");
        table.Columns.Add("ColumnName", typeof(string));
        table.Columns.Add("ColumnOrdinal", typeof(int));
        AddDataTypeColumn(table);
        table.Columns.Add("DataTypeName", typeof(string));
        table.Columns.Add("AllowDBNull", typeof(bool));
        table.Columns.Add("ColumnSize", typeof(int));
        table.Columns.Add("NumericPrecision", typeof(int));
        table.Columns.Add("NumericScale", typeof(int));
        for (int i = 0; i < columns.Length; i++)
        {
            var c = columns[i];
            var row = table.NewRow();
            row["ColumnName"] = c.Name; row["ColumnOrdinal"] = i;
            row["DataType"] = Values.ClrType(c.TypeTag); row["DataTypeName"] = c.TypeTag.ToString();
            row["AllowDBNull"] = c.Nullable;
            if (c.MaxLen is { } len) row["ColumnSize"] = checked((int)len);
            if (c.Precision is { } precision) row["NumericPrecision"] = checked((int)precision);
            if (c.Scale is { } scale) row["NumericScale"] = scale;
            table.Rows.Add(row);
        }
        return table;
    }

    [UnconditionalSuppressMessage("Trimming", "IL2111",
        Justification = "This schema column stores Type objects as values; it does not reflect over or serialize System.Type members.")]
    private static void AddDataTypeColumn(DataTable table) => table.Columns.Add("DataType", typeof(Type));
    public override IEnumerator GetEnumerator() => new DbEnumerator(this, closeReader: false);
    public override void Close()
    {
        if (closed) return;
        closed = true; current = false;
        try { cursor?.CloseChecked(); }
        catch (TrixErrorException e) { throw TrixDbException.From(e); }
        finally
        {
            cursor?.Dispose(); cursor = null;
            scope?.Dispose();
            if (behavior.HasFlag(CommandBehavior.CloseConnection)) connection.Close();
        }
    }
    protected override void Dispose(bool disposing) { if (disposing) Close(); base.Dispose(disposing); }
}

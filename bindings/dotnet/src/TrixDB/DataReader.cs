using System.Collections;
using System.Data;
using System.Data.Common;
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
    private RowBatch batch;
    private int index = -1;
    private bool closed, hasRows, started, current;
    internal TrixDbDataReader(ColumnDescriptor[] columns, TrixCursor? cursor, CommandBehavior behavior,
        TrixDbConnection connection, int affected, TrixDbCommand.ExecutionScope? scope = null)
    {
        this.columns = columns; this.cursor = cursor; this.behavior = behavior;
        this.connection = connection; this.affected = affected; this.scope = scope;
        batch = new RowBatch([], 0, cursor is null);
    }
    private void Fill()
    {
        if (closed) throw new InvalidOperationException("Reader is closed.");
        if (cursor is null || batch.Eof) return;
        try { batch = cursor.Fetch(256, 1024 * 1024); index = -1; }
        catch (TrixErrorException e) { throw scope?.Map(e) ?? TrixDbException.From(e); }
        if (batch.Rows.Length == 0 && !batch.Eof) throw new InvalidOperationException("Native fetch made no progress.");
        hasRows |= batch.Rows.Length > 0;
    }
    public override bool Read()
    {
        if (closed) throw new InvalidOperationException("Reader is closed.");
        if (started && behavior.HasFlag(CommandBehavior.SingleRow)) { current = false; return false; }
        started = true;
        if (index + 1 >= batch.Rows.Length && !batch.Eof) Fill();
        current = ++index < batch.Rows.Length;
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
        get { if (!started && batch.Rows.Length == 0 && !batch.Eof) Fill(); return hasRows; }
    }
    public override int FieldCount => columns.Length;
    public override int Depth => 0;
    public override bool IsClosed => closed;
    public override int RecordsAffected => affected;
    public override bool NextResult() => false;
    public override string GetName(int ordinal) => columns[ordinal].Name;
    public override int GetOrdinal(string name)
    {
        for (int i = 0; i < columns.Length; i++) if (columns[i].Name == name) return i;
        for (int i = 0; i < columns.Length; i++)
            if (string.Equals(columns[i].Name, name, StringComparison.OrdinalIgnoreCase)) return i;
        throw new IndexOutOfRangeException(name);
    }
    public override Type GetFieldType(int ordinal) => Values.ClrType(columns[ordinal].TypeTag);
    public override string GetDataTypeName(int ordinal) => columns[ordinal].TypeTag.ToString();
    public override object GetValue(int ordinal)
    {
        if (!current || closed) throw new InvalidOperationException("Reader is not on a row.");
        object value = Values.Decode(batch.Rows[index].Values[ordinal]);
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
        int n = Math.Min(values.Length, FieldCount);
        for (int i = 0; i < n; i++) values[i] = GetValue(i);
        return n;
    }
    public override object this[int ordinal] => GetValue(ordinal);
    public override object this[string name] => GetValue(GetOrdinal(name));
    public override bool IsDBNull(int ordinal) => GetValue(ordinal) is DBNull;
    public override bool GetBoolean(int ordinal) => Convert.ToBoolean(GetValue(ordinal), CultureInfo.InvariantCulture);
    public override byte GetByte(int ordinal) => Convert.ToByte(GetValue(ordinal), CultureInfo.InvariantCulture);
    public override short GetInt16(int ordinal) => Convert.ToInt16(GetValue(ordinal), CultureInfo.InvariantCulture);
    public override int GetInt32(int ordinal) => Convert.ToInt32(GetValue(ordinal), CultureInfo.InvariantCulture);
    public override long GetInt64(int ordinal) => Convert.ToInt64(GetValue(ordinal), CultureInfo.InvariantCulture);
    public override float GetFloat(int ordinal) => Convert.ToSingle(GetValue(ordinal), CultureInfo.InvariantCulture);
    public override double GetDouble(int ordinal) => Convert.ToDouble(GetValue(ordinal), CultureInfo.InvariantCulture);
    public override decimal GetDecimal(int ordinal) => Convert.ToDecimal(GetValue(ordinal), CultureInfo.InvariantCulture);
    public override string GetString(int ordinal) => (string)GetValue(ordinal);
    public override char GetChar(int ordinal) => GetString(ordinal)[0];
    public override Guid GetGuid(int ordinal) => (Guid)GetValue(ordinal);
    public override DateTime GetDateTime(int ordinal) => (DateTime)GetValue(ordinal);
    public override long GetBytes(int ordinal, long dataOffset, byte[]? buffer, int bufferOffset, int length) =>
        Copy((byte[])GetValue(ordinal), dataOffset, buffer, bufferOffset, length);
    public override long GetChars(int ordinal, long dataOffset, char[]? buffer, int bufferOffset, int length) =>
        Copy(GetString(ordinal).ToCharArray(), dataOffset, buffer, bufferOffset, length);
    private static long Copy<T>(T[] source, long offset, T[]? buffer, int dest, int length)
    {
        if (buffer is null) return source.LongLength;
        if (offset < 0 || offset > source.LongLength) throw new ArgumentOutOfRangeException(nameof(offset));
        int n = Math.Min(length, source.Length - checked((int)offset));
        Array.Copy(source, offset, buffer, dest, n);
        return n;
    }
    public override DataTable GetSchemaTable()
    {
        var table = new DataTable("SchemaTable");
        table.Columns.Add("ColumnName", typeof(string));
        table.Columns.Add("ColumnOrdinal", typeof(int));
        table.Columns.Add("DataType", typeof(Type));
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

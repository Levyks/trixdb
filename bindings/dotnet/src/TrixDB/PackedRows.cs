using System.Buffers.Binary;
using System.Globalization;
using System.Text;

namespace TrixDB;

// Owned TRB1 batch. The fixed slots can be read without allocating per-cell objects.
internal readonly struct PackedRows
{
    private const int Header = 24, Cell = 16;
    private static readonly UTF8Encoding Utf8 = new(false, true);
    private readonly byte[] bytes;
    private readonly int columns, payloadStart;
    internal int Rows { get; }
    internal bool Eof { get; }
    internal int Columns => columns;

    internal PackedRows(byte[] bytes)
    {
        this.bytes = bytes;
        if (bytes.Length < Header || U32(0) != 0x31425254) throw Invalid();
        uint rows = U32(4), cols = U32(8), eof = U32(12);
        ulong cells = (ulong)rows * cols;
        if (rows > int.MaxValue || cols > int.MaxValue || (rows == 0) != (cols == 0)
            || eof > 1 || U64(16) > long.MaxValue || cells > (ulong)((bytes.Length - Header) / Cell))
            throw Invalid();
        Rows = (int)rows; columns = (int)cols; Eof = eof != 0;
        payloadStart = Header + (int)cells * Cell;
        for (int pos = Header; pos < payloadStart; pos += Cell)
        {
            uint tag = U32(pos), aux = U32(pos + 4);
            ulong value = U64(pos + 8);
            if (tag > 14 || (tag == 1 && value > 1) || (tag == 8 && unchecked((int)aux) is < short.MinValue or > short.MaxValue)
                || (tag == 12 && aux != 16) || ((tag == 13 || tag == 14) && aux != 16)) throw Invalid();
            if (tag is 4 or 5 or 7 or 12 or 13 or 14)
                if (value < (ulong)payloadStart || value > (ulong)bytes.Length || aux > (ulong)bytes.Length - value)
                    throw Invalid();
        }
    }

    private static InvalidOperationException Invalid() => new("Invalid packed row batch.");
    private uint U32(int p) => BinaryPrimitives.ReadUInt32LittleEndian(bytes.AsSpan(p, 4));
    private ulong U64(int p) => BinaryPrimitives.ReadUInt64LittleEndian(bytes.AsSpan(p, 8));
    private int Slot(int row, int column)
    {
        if ((uint)row >= (uint)Rows || (uint)column >= (uint)columns) throw new IndexOutOfRangeException();
        return Header + (row * columns + column) * Cell;
    }
    internal bool TryInt64(int row, int column, out long value)
    {
        int pos = Slot(row, column);
        value = unchecked((long)U64(pos + 8));
        return U32(pos) == 2;
    }
    internal object Value(int row, int column)
    {
        int pos = Slot(row, column);
        uint tag = U32(pos), aux = U32(pos + 4);
        ulong raw = U64(pos + 8);
        long signed = unchecked((long)raw);
        ReadOnlySpan<byte> payload = tag is 4 or 5 or 7 or 12
            ? bytes.AsSpan(checked((int)raw), checked((int)aux)) : default;
        return tag switch
        {
            0 => DBNull.Value,
            1 => raw != 0,
            2 => signed,
            3 => BitConverter.Int64BitsToDouble(signed),
            4 => decimal.Parse(Utf8.GetString(payload), NumberStyles.Float, CultureInfo.InvariantCulture),
            5 => Utf8.GetString(payload),
            6 => DateTime.UnixEpoch.AddTicks(checked(signed * 10)),
            7 => payload.ToArray(),
            8 => new DateTimeOffset(DateTime.UnixEpoch.AddTicks(checked(signed * 10)))
                .ToOffset(TimeSpan.FromMinutes(unchecked((int)aux))),
            9 or 11 => TimeSpan.FromTicks(checked(signed * 10)),
            10 => new TrixDbYearMonthInterval(unchecked((int)signed)),
            12 => new Guid(payload, bigEndian: true),
            _ => throw Invalid()
        };
    }
}

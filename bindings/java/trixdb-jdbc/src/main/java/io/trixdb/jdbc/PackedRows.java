package io.trixdb.jdbc;

import io.trixdb.nativeffi.FfiValue;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.StandardCharsets;
import java.sql.SQLException;
import java.util.Arrays;

/** Owned TRB1 batch. Slots are indexed directly; variable values are decoded on demand. */
final class PackedRows {
    private static final int HEADER = 24, CELL = 16;
    private final byte[] bytes;
    private final ByteBuffer buffer;
    final int rows, columns;
    final long logicalBytes;
    final boolean eof;
    private final int payloadStart;

    PackedRows(byte[] bytes) throws SQLException {
        this.bytes = bytes;
        buffer = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN);
        if (bytes.length < HEADER || buffer.getInt(0) != 0x31425254) throw invalid();
        rows = buffer.getInt(4);
        columns = buffer.getInt(8);
        int end = buffer.getInt(12);
        logicalBytes = buffer.getLong(16);
        long cells = (long) rows * columns;
        if (rows < 0 || columns < 0 || ((rows == 0) != (columns == 0)) || end < 0 || end > 1
                || logicalBytes < 0 || cells > (bytes.length - HEADER) / CELL) throw invalid();
        eof = end != 0;
        payloadStart = HEADER + (int) cells * CELL;
        for (int pos = HEADER; pos < payloadStart; pos += CELL) {
            int tag = buffer.getInt(pos), aux = buffer.getInt(pos + 4);
            long value = buffer.getLong(pos + 8);
            if (tag < 0 || tag > 14 || (tag == 1 && value != 0 && value != 1)
                    || (tag == 8 && (aux < Short.MIN_VALUE || aux > Short.MAX_VALUE))
                    || (tag == 12 && aux != 16) || ((tag == 13 || tag == 14) && aux != 16)) throw invalid();
            if (tag == 4 || tag == 5 || tag == 7 || tag >= 12) {
                if (aux < 0 || value < payloadStart || value > bytes.length || aux > bytes.length - value) throw invalid();
            }
        }
    }

    private static SQLException invalid() { return new SQLException("Invalid packed row batch", "XX000"); }
    private int slot(int row, int column) { return HEADER + (row * columns + column) * CELL; }
    int tag(int row, int column) { return buffer.getInt(slot(row, column)); }
    long integer(int row, int column) { return buffer.getLong(slot(row, column) + 8); }
    FfiValue value(int row, int column) throws SQLException {
        int pos = slot(row, column), tag = buffer.getInt(pos), aux = buffer.getInt(pos + 4);
        long v = buffer.getLong(pos + 8);
        return switch (tag) {
            case 0 -> FfiValue.Null.INSTANCE;
            case 1 -> new FfiValue.Bool(v != 0);
            case 2 -> new FfiValue.Int64(v);
            case 3 -> new FfiValue.Float64(Double.longBitsToDouble(v));
            case 4 -> new FfiValue.Decimal(string(v, aux));
            case 5 -> new FfiValue.Varchar(string(v, aux));
            case 6 -> new FfiValue.Timestamp(v);
            case 7 -> new FfiValue.Bytes(payload(v, aux));
            case 8 -> new FfiValue.TimestampTz(v, (short) aux);
            case 9 -> new FfiValue.Time(v);
            case 10 -> new FfiValue.IntervalYm((int) v);
            case 11 -> new FfiValue.IntervalDs(v);
            case 12 -> new FfiValue.Uuid(payload(v, aux));
            case 13, 14 -> new FfiValue.Lob(buffer.getLong((int) v), buffer.getLong((int) v + 8), tag == 13);
            default -> throw invalid();
        };
    }

    private byte[] payload(long offset, int length) {
        return Arrays.copyOfRange(bytes, (int) offset, (int) offset + length);
    }

    private String string(long offset, int length) throws SQLException {
        try {
            return StandardCharsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(bytes, (int) offset, length)).toString();
        } catch (CharacterCodingException e) {
            throw new SQLException("Invalid UTF-8 in packed row batch", "XX000", e);
        }
    }
}

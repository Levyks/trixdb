package io.trixdb.jdbc;

import io.trixdb.nativeffi.ColumnDescriptor;
import io.trixdb.nativeffi.FfiRow;
import io.trixdb.nativeffi.FfiValue;
import io.trixdb.nativeffi.SqlTypeTag;
import io.trixdb.nativeffi.TrixCursor;
import io.trixdb.nativeffi.TrixError;

import java.io.ByteArrayInputStream;
import java.io.InputStream;
import java.io.Reader;
import java.io.StringReader;
import java.math.BigDecimal;
import java.math.RoundingMode;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.sql.Array;
import java.sql.Blob;
import java.sql.Clob;
import java.sql.Date;
import java.sql.NClob;
import java.sql.Ref;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.RowId;
import java.sql.SQLException;
import java.sql.SQLWarning;
import java.sql.SQLXML;
import java.sql.Statement;
import java.sql.Time;
import java.sql.Timestamp;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.Calendar;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.UUID;

/**
 * Forward-only streaming JDBC {@link ResultSet} over either a native {@link TrixCursor}
 * (fetching bounded packed batches with zero per-cell JNI calls) or an in-memory
 * list of {@link FfiRow}s (for generated keys and metadata results).
 */
public final class TrixResultSet implements ResultSet {
    private static final long DEFAULT_MAX_BATCH_BYTES = 4L * 1024L * 1024L;

    private final Statement statement;
    private TrixCursor cursor;
    private final TrixCancellation.Scope scope;
    private final List<ColumnDescriptor> columns;
    private final Map<String, Integer> columnIndexByLowerName;
    private final TrixResultSetMetaData metaData;
    private final int maxRows;

    private int fetchSize;
    private List<FfiRow> currentBatch;
    private PackedRows packed;
    private boolean onRow;
    private long rowGeneration;
    private int batchIndex = -1;
    private boolean eof;
    private int totalRowsRead;
    private FfiRow currentRow;
    private boolean lastWasNull;
    private boolean closed;
    private final boolean closeStatementOnClose;

    public TrixResultSet(
            Statement statement,
            TrixCursor cursor,
            int fetchSize,
            int maxRows,
            boolean closeStatementOnClose,
            TrixCancellation.Scope scope) {
        this.statement = statement;
        this.cursor = cursor;
        this.scope = scope;
        TrixTransportMetrics.describeCall();
        this.columns = cursor.columns();
        this.columnIndexByLowerName = buildNameMap(this.columns);
        this.metaData = new TrixResultSetMetaData(this.columns);
        this.fetchSize = Math.max(1, fetchSize);
        this.maxRows = maxRows;
        this.currentBatch = List.of();
        this.eof = false;
        this.closeStatementOnClose = closeStatementOnClose;
    }

    public static TrixResultSet inMemory(
            Statement statement,
            List<ColumnDescriptor> columns,
            List<FfiRow> rows) {
        return new TrixResultSet(statement, columns, rows);
    }

    private TrixResultSet(Statement statement, List<ColumnDescriptor> columns, List<FfiRow> rows) {
        this.statement = statement;
        this.cursor = null;
        this.scope = null;
        this.columns = List.copyOf(columns);
        this.columnIndexByLowerName = buildNameMap(this.columns);
        this.metaData = new TrixResultSetMetaData(this.columns);
        this.fetchSize = Math.max(1, rows.size());
        this.maxRows = 0;
        this.currentBatch = List.copyOf(rows);
        this.eof = true;
        this.closeStatementOnClose = false;
    }

    private static Map<String, Integer> buildNameMap(List<ColumnDescriptor> cols) {
        Map<String, Integer> map = new HashMap<>(cols.size() * 2);
        for (int i = 0; i < cols.size(); i++) {
            String lower = cols.get(i).name().toLowerCase(Locale.ROOT);
            map.putIfAbsent(lower, i + 1);
        }
        return map;
    }

    private void ensureOpen() throws SQLException {
        if (closed) {
            throw TrixErrorMapper.closed("ResultSet");
        }
    }

    private void checkCell(int columnIndex) throws SQLException {
        ensureOpen();
        if (!onRow) {
            throw new SQLException("ResultSet is not positioned on a row", "24000");
        }
        if (columnIndex < 1 || columnIndex > columns.size()) {
            throw new SQLException("Column index out of range: " + columnIndex, "07009");
        }
    }

    private FfiValue cell(int columnIndex) throws SQLException {
        checkCell(columnIndex);
        FfiValue val = packed != null ? packed.value(batchIndex, columnIndex - 1)
                : currentRow.values().get(columnIndex - 1);
        lastWasNull = (val == null || val instanceof FfiValue.Null);
        return val;
    }

    @Override
    public boolean next() throws SQLException {
        ensureOpen();
        releaseCurrentLobs();
        if (maxRows > 0 && totalRowsRead >= maxRows) {
            currentRow = null;
            releaseNative(false);
            return false;
        }
        while (true) {
            int nextIdx = batchIndex + 1;
            if (nextIdx < (packed != null ? packed.rows : currentBatch.size())) {
                batchIndex = nextIdx;
                currentRow = packed == null ? currentBatch.get(batchIndex) : null;
                onRow = true;
                totalRowsRead++;
                return true;
            }
            if (eof || cursor == null) {
                currentRow = null;
                if (eof) {
                    releaseNative(false);
                }
                return false;
            }
            int remaining = maxRows > 0 ? Math.min(fetchSize, maxRows - totalRowsRead) : fetchSize;
            try {
                packed = new PackedRows(cursor.fetchPacked(
                        Math.max(1, remaining), DEFAULT_MAX_BATCH_BYTES,
                        java.util.Optional.of(TrixLobSupport.CHUNK_BYTES)));
                if (packed.rows > 0 && packed.columns != columns.size()) {
                    throw new SQLException("Packed column count mismatch", "XX000");
                }
                TrixTransportMetrics.fetchCall(packed.rows, packed.logicalBytes);
                batchIndex = -1;
                eof = packed.eof;
                if (packed.rows == 0 && !eof) throw new SQLException("Native fetch made no progress", "XX000");
                if (packed.rows == 0 && eof) {
                    currentRow = null;
                    releaseNative(false);
                    return false;
                }
            } catch (SQLException err) {
                currentRow = null;
                packed = null;
                releaseNative(false);
                throw err;
            } catch (TrixError err) {
                currentRow = null;
                currentBatch = List.of();
                packed = null;
                releaseNative(true);
                if (statement instanceof TrixStatement ts) {
                    ts.connection.handleError(err);
                }
                throw TrixErrorMapper.toSqlException(err);
            }
        }
    }

    private void releaseCurrentLobs() throws SQLException {
        FfiRow row = currentRow;
        boolean wasOnRow = onRow;
        onRow = false;
        rowGeneration++;
        currentRow = null;
        if (!wasOnRow || cursor == null) {
            return;
        }
        try {
            if (packed != null) {
                for (int col = 0; col < packed.columns; col++) {
                    int tag = packed.tag(batchIndex, col);
                    if (tag == 13 || tag == 14) {
                        FfiValue.Lob lob = (FfiValue.Lob) packed.value(batchIndex, col);
                        TrixTransportMetrics.nativeCall();
                        cursor.releaseLob(lob.id);
                    }
                }
            } else if (row != null) {
                for (FfiValue value : row.values()) {
                    if (value instanceof FfiValue.Lob lob) {
                        TrixTransportMetrics.nativeCall();
                        cursor.releaseLob(lob.id);
                    }
                }
            }
        } catch (TrixError error) {
            currentBatch = List.of();
            releaseNative(false);
            throw mapLobError(error);
        }
    }

    // Native LOBs are row-scoped. An already opened stream must fail even when
    // its next bytes are buffered after the result set advances or closes.
    private TrixLobSupport.Source lobSource(FfiValue.Lob lob) {
        long generation = rowGeneration;
        return new TrixLobSupport.Source() {
            @Override
            public long byteLength() {
                return lob.length;
            }

            @Override
            public void checkOpen() throws SQLException {
                if (cursor == null || rowGeneration != generation || !onRow) {
                    throw TrixErrorMapper.closed("LOB");
                }
            }

            @Override
            public byte[] read(long offset, int bytes) throws SQLException {
                checkOpen();
                try {
                    TrixTransportMetrics.nativeCall();
                    return cursor.readLob(lob.id, offset, bytes);
                } catch (TrixError error) {
                    throw mapLobError(error);
                }
            }
        };
    }

    private SQLException mapLobError(TrixError error) {
        if (statement instanceof TrixStatement ts) {
            ts.connection.handleError(error);
        }
        return TrixErrorMapper.toSqlException(error);
    }

    private void releaseNative(boolean forceClose) {
        TrixCursor current = cursor;
        if (current != null) {
            cursor = null;
            try {
                TrixTransportMetrics.closeCalls(2);
                if (forceClose) {
                    current.closeChecked();
                } else {
                    try {
                        current.closeChecked();
                    } catch (TrixError ignored) {
                        // Exhaustion cleanup; a real fetch error was already surfaced.
                    }
                }
            } finally {
                current.close();
            }
        }
        if (scope != null) {
            if (statement instanceof TrixStatement ts) {
                ts.releaseScope(scope);
            } else {
                scope.close();
            }
        }
    }

    @Override
    public void close() throws SQLException {
        if (closed) {
            return;
        }
        closed = true;
        currentRow = null;
        onRow = false;
        rowGeneration++;
        packed = null;
        currentBatch = List.of();
        SQLException failure = null;
        TrixCursor current = cursor;
        cursor = null;
        if (current != null) {
            try {
                TrixTransportMetrics.closeCalls(2);
                current.closeChecked();
            } catch (TrixError err) {
                failure = TrixErrorMapper.toSqlException(err);
                if (statement instanceof TrixStatement ts) {
                    ts.connection.handleError(err);
                }
            } finally {
                current.close();
            }
        }
        if (scope != null) {
            if (statement instanceof TrixStatement ts) {
                ts.releaseScope(scope);
            } else {
                scope.close();
            }
        }
        if (closeStatementOnClose && statement != null) {
            try {
                statement.close();
            } catch (SQLException ex) {
                if (failure == null) {
                    failure = ex;
                } else {
                    failure.setNextException(ex);
                }
            }
        }
        if (failure != null) {
            throw failure;
        }
    }

    @Override
    public boolean wasNull() throws SQLException {
        ensureOpen();
        return lastWasNull;
    }

    @Override
    public int findColumn(String columnLabel) throws SQLException {
        ensureOpen();
        if (columnLabel == null) {
            throw new SQLException("Column label cannot be null", "42S22");
        }
        Integer idx = columnIndexByLowerName.get(columnLabel.toLowerCase(Locale.ROOT));
        if (idx == null) {
            throw new SQLException("Column not found: " + columnLabel, "42S22");
        }
        return idx;
    }

    @Override
    public String getString(int columnIndex) throws SQLException {
        FfiValue val = cell(columnIndex);
        if (lastWasNull) return null;
        if (val instanceof FfiValue.Varchar s) return s.value;
        if (val instanceof FfiValue.Int64 i) return Long.toString(i.value);
        if (val instanceof FfiValue.Decimal d) return d.text;
        if (val instanceof FfiValue.Float64 f) return Double.toString(f.value);
        if (val instanceof FfiValue.Bool b) return Boolean.toString(b.value);
        if (val instanceof FfiValue.Bytes b) return new String(b.value, StandardCharsets.UTF_8);
        if (val instanceof FfiValue.Uuid uuid) return TrixTypeCodec.toUuid(uuid).toString();
        if (val instanceof FfiValue.Lob lob) {
            return new String(TrixLobSupport.materialize(lobSource(lob)), StandardCharsets.UTF_8);
        }
        if (val instanceof FfiValue.Timestamp ts) {
            SqlTypeTag tag = columns.get(columnIndex - 1).typeTag();
            if (tag == SqlTypeTag.DATE || tag == SqlTypeTag.DATE_ONLY) {
                return TrixTypeCodec.microsToLocalDate(ts.micros).toString();
            }
            return Timestamp.valueOf(TrixTypeCodec.microsToLocalDateTime(ts.micros)).toString();
        }
        if (val instanceof FfiValue.TimestampTz tz) {
            return OffsetDateTime.ofInstant(
                    TrixTypeCodec.microsToInstant(tz.utcMicros),
                    ZoneOffset.ofTotalSeconds(tz.offsetMinutes * 60)).toString();
        }
        if (val instanceof FfiValue.Time t) {
            return TrixTypeCodec.microsToLocalTime(t.micros).toString();
        }
        return String.valueOf(TrixTypeCodec.toJavaObject(val, columns.get(columnIndex - 1).typeTag()));
    }

    @Override
    public boolean getBoolean(int columnIndex) throws SQLException {
        FfiValue val = cell(columnIndex);
        if (lastWasNull) return false;
        if (val instanceof FfiValue.Bool b) return b.value;
        if (val instanceof FfiValue.Int64 i) return i.value != 0;
        if (val instanceof FfiValue.Decimal d) return new BigDecimal(d.text).compareTo(BigDecimal.ZERO) != 0;
        if (val instanceof FfiValue.Float64 f) return f.value != 0.0;
        if (val instanceof FfiValue.Varchar s) {
            String t = s.value.trim().toLowerCase(Locale.ROOT);
            return t.equals("true") || t.equals("1") || t.equals("t") || t.equals("y") || t.equals("yes");
        }
        throw new SQLException("Cannot convert value to boolean at column " + columnIndex, "22018");
    }

    @Override
    public byte getByte(int columnIndex) throws SQLException {
        long v = getLong(columnIndex);
        if (lastWasNull) return 0;
        if (v < Byte.MIN_VALUE || v > Byte.MAX_VALUE) {
            throw new SQLException("Numeric value out of byte range: " + v, "22003");
        }
        return (byte) v;
    }

    @Override
    public short getShort(int columnIndex) throws SQLException {
        long v = getLong(columnIndex);
        if (lastWasNull) return 0;
        if (v < Short.MIN_VALUE || v > Short.MAX_VALUE) {
            throw new SQLException("Numeric value out of short range: " + v, "22003");
        }
        return (short) v;
    }

    @Override
    public int getInt(int columnIndex) throws SQLException {
        long v = getLong(columnIndex);
        if (lastWasNull) return 0;
        if (v < Integer.MIN_VALUE || v > Integer.MAX_VALUE) {
            throw new SQLException("Numeric value out of int range: " + v, "22003");
        }
        return (int) v;
    }

    @Override
    public long getLong(int columnIndex) throws SQLException {
        if (packed != null) {
            checkCell(columnIndex);
            int tag = packed.tag(batchIndex, columnIndex - 1);
            if (tag == 2 || tag == 0) {
                lastWasNull = tag == 0;
                return lastWasNull ? 0 : packed.integer(batchIndex, columnIndex - 1);
            }
        }
        FfiValue val = cell(columnIndex);
        if (lastWasNull) return 0L;
        if (val instanceof FfiValue.Int64 i) return i.value;
        if (val instanceof FfiValue.Decimal d) {
            try {
                return new BigDecimal(d.text).longValueExact();
            } catch (ArithmeticException e) {
                return new BigDecimal(d.text).longValue();
            }
        }
        if (val instanceof FfiValue.Float64 f) return (long) f.value;
        if (val instanceof FfiValue.Bool b) return b.value ? 1L : 0L;
        if (val instanceof FfiValue.Varchar s) {
            try {
                return Long.parseLong(s.value.trim());
            } catch (NumberFormatException e) {
                throw new SQLException("Cannot parse long from '" + s.value + "'", "22018", e);
            }
        }
        throw new SQLException("Cannot convert value to long at column " + columnIndex, "22018");
    }

    @Override
    public float getFloat(int columnIndex) throws SQLException {
        double d = getDouble(columnIndex);
        return lastWasNull ? 0.0f : (float) d;
    }

    @Override
    public double getDouble(int columnIndex) throws SQLException {
        FfiValue val = cell(columnIndex);
        if (lastWasNull) return 0.0;
        if (val instanceof FfiValue.Float64 f) return f.value;
        if (val instanceof FfiValue.Int64 i) return (double) i.value;
        if (val instanceof FfiValue.Decimal d) return new BigDecimal(d.text).doubleValue();
        if (val instanceof FfiValue.Bool b) return b.value ? 1.0 : 0.0;
        if (val instanceof FfiValue.Varchar s) {
            try {
                return Double.parseDouble(s.value.trim());
            } catch (NumberFormatException e) {
                throw new SQLException("Cannot parse double from '" + s.value + "'", "22018", e);
            }
        }
        throw new SQLException("Cannot convert value to double at column " + columnIndex, "22018");
    }

    @Override
    public BigDecimal getBigDecimal(int columnIndex) throws SQLException {
        FfiValue val = cell(columnIndex);
        if (lastWasNull) return null;
        if (val instanceof FfiValue.Decimal d) return new BigDecimal(d.text);
        if (val instanceof FfiValue.Int64 i) return BigDecimal.valueOf(i.value);
        if (val instanceof FfiValue.Float64 f) return BigDecimal.valueOf(f.value);
        if (val instanceof FfiValue.Varchar s) {
            try {
                return new BigDecimal(s.value.trim());
            } catch (NumberFormatException e) {
                throw new SQLException("Cannot parse BigDecimal from '" + s.value + "'", "22018", e);
            }
        }
        throw new SQLException("Cannot convert value to BigDecimal at column " + columnIndex, "22018");
    }

    @Override
    @Deprecated
    public BigDecimal getBigDecimal(int columnIndex, int scale) throws SQLException {
        BigDecimal bd = getBigDecimal(columnIndex);
        return bd == null ? null : bd.setScale(scale, RoundingMode.HALF_UP);
    }

    @Override
    public byte[] getBytes(int columnIndex) throws SQLException {
        FfiValue val = cell(columnIndex);
        if (lastWasNull) return null;
        if (val instanceof FfiValue.Bytes b) return b.value.clone();
        if (val instanceof FfiValue.Varchar s) return s.value.getBytes(StandardCharsets.UTF_8);
        if (val instanceof FfiValue.Lob lob) return TrixLobSupport.materialize(lobSource(lob));
        throw new SQLException("Cannot convert value to byte[] at column " + columnIndex, "22018");
    }

    @Override
    public Date getDate(int columnIndex) throws SQLException {
        FfiValue val = cell(columnIndex);
        if (lastWasNull) return null;
        if (val instanceof FfiValue.Timestamp ts) {
            return Date.valueOf(TrixTypeCodec.microsToLocalDate(ts.micros));
        }
        if (val instanceof FfiValue.TimestampTz tz) {
            return Date.valueOf(OffsetDateTime.ofInstant(
                    TrixTypeCodec.microsToInstant(tz.utcMicros),
                    ZoneOffset.ofTotalSeconds(tz.offsetMinutes * 60)).toLocalDate());
        }
        if (val instanceof FfiValue.Varchar s) {
            return Date.valueOf(LocalDate.parse(s.value.trim()));
        }
        throw new SQLException("Cannot convert value to Date at column " + columnIndex, "22007");
    }

    @Override
    public Time getTime(int columnIndex) throws SQLException {
        FfiValue val = cell(columnIndex);
        if (lastWasNull) return null;
        if (val instanceof FfiValue.Time t) {
            return Time.valueOf(TrixTypeCodec.microsToLocalTime(t.micros));
        }
        if (val instanceof FfiValue.Timestamp ts) {
            return Time.valueOf(TrixTypeCodec.microsToLocalDateTime(ts.micros).toLocalTime());
        }
        if (val instanceof FfiValue.Varchar s) {
            return Time.valueOf(LocalTime.parse(s.value.trim()));
        }
        throw new SQLException("Cannot convert value to Time at column " + columnIndex, "22007");
    }

    @Override
    public Timestamp getTimestamp(int columnIndex) throws SQLException {
        FfiValue val = cell(columnIndex);
        if (lastWasNull) return null;
        if (val instanceof FfiValue.Timestamp ts) {
            return Timestamp.valueOf(TrixTypeCodec.microsToLocalDateTime(ts.micros));
        }
        if (val instanceof FfiValue.TimestampTz tz) {
            return Timestamp.from(TrixTypeCodec.microsToInstant(tz.utcMicros));
        }
        if (val instanceof FfiValue.Varchar s) {
            return Timestamp.valueOf(s.value.trim());
        }
        throw new SQLException("Cannot convert value to Timestamp at column " + columnIndex, "22007");
    }

    @Override
    public Object getObject(int columnIndex) throws SQLException {
        FfiValue val = cell(columnIndex);
        if (lastWasNull) return null;
        if (val instanceof FfiValue.Lob lob) {
            return lob.text ? getString(columnIndex) : getBytes(columnIndex);
        }
        return TrixTypeCodec.toJavaObject(val, columns.get(columnIndex - 1).typeTag());
    }

    @Override
    @SuppressWarnings("unchecked")
    public <T> T getObject(int columnIndex, Class<T> type) throws SQLException {
        if (type == null) {
            throw new SQLException("Target class cannot be null", "22023");
        }
        if (type == String.class) return (T) getString(columnIndex);
        if (type == BigDecimal.class) return (T) getBigDecimal(columnIndex);
        if (type == Boolean.class) {
            boolean b = getBoolean(columnIndex);
            return lastWasNull ? null : (T) Boolean.valueOf(b);
        }
        if (type == Byte.class) {
            byte b = getByte(columnIndex);
            return lastWasNull ? null : (T) Byte.valueOf(b);
        }
        if (type == Short.class) {
            short s = getShort(columnIndex);
            return lastWasNull ? null : (T) Short.valueOf(s);
        }
        if (type == Integer.class) {
            int i = getInt(columnIndex);
            return lastWasNull ? null : (T) Integer.valueOf(i);
        }
        if (type == Long.class) {
            long l = getLong(columnIndex);
            return lastWasNull ? null : (T) Long.valueOf(l);
        }
        if (type == Float.class) {
            float f = getFloat(columnIndex);
            return lastWasNull ? null : (T) Float.valueOf(f);
        }
        if (type == Double.class) {
            double d = getDouble(columnIndex);
            return lastWasNull ? null : (T) Double.valueOf(d);
        }
        if (type == byte[].class) return (T) getBytes(columnIndex);
        if (type == Date.class) return (T) getDate(columnIndex);
        if (type == Time.class) return (T) getTime(columnIndex);
        if (type == Timestamp.class) return (T) getTimestamp(columnIndex);
        if (type == LocalDate.class) {
            Date d = getDate(columnIndex);
            return d == null ? null : (T) d.toLocalDate();
        }
        if (type == LocalTime.class) {
            Time t = getTime(columnIndex);
            return t == null ? null : (T) t.toLocalTime();
        }
        if (type == LocalDateTime.class) {
            Timestamp ts = getTimestamp(columnIndex);
            return ts == null ? null : (T) ts.toLocalDateTime();
        }
        if (type == OffsetDateTime.class) {
            FfiValue val = cell(columnIndex);
            if (lastWasNull) return null;
            if (val instanceof FfiValue.TimestampTz tz) {
                return (T) OffsetDateTime.ofInstant(
                        TrixTypeCodec.microsToInstant(tz.utcMicros),
                        ZoneOffset.ofTotalSeconds(tz.offsetMinutes * 60));
            }
            if (val instanceof FfiValue.Timestamp ts) {
                return (T) TrixTypeCodec.microsToLocalDateTime(ts.micros).atOffset(ZoneOffset.UTC);
            }
            throw new SQLException("Cannot convert value to OffsetDateTime", "22007");
        }
        if (type == Instant.class) {
            FfiValue val = cell(columnIndex);
            if (lastWasNull) return null;
            if (val instanceof FfiValue.Timestamp ts) {
                return (T) TrixTypeCodec.microsToInstant(ts.micros);
            }
            if (val instanceof FfiValue.TimestampTz tz) {
                return (T) TrixTypeCodec.microsToInstant(tz.utcMicros);
            }
            throw new SQLException("Cannot convert value to Instant", "22007");
        }
        if (type == UUID.class) {
            FfiValue value = cell(columnIndex);
            if (lastWasNull) return null;
            if (value instanceof FfiValue.Uuid uuid) return type.cast(TrixTypeCodec.toUuid(uuid));
            // BINARY(16) and RAW(16), where the vendors keep a UUID.
            byte[] bytes = value instanceof FfiValue.Bytes ? getBytes(columnIndex) : null;
            if (bytes != null && bytes.length == 16) {
                return type.cast(TrixTypeCodec.toUuid(new FfiValue.Uuid(bytes)));
            }
            try {
                return type.cast(UUID.fromString(getString(columnIndex)));
            } catch (IllegalArgumentException e) {
                throw new SQLException("Cannot convert value to UUID", "22018", e);
            }
        }
        if (type == Blob.class) return type.cast(getBlob(columnIndex));
        if (type == Clob.class) return type.cast(getClob(columnIndex));
        if (type == NClob.class) return type.cast(getNClob(columnIndex));
        Object obj = getObject(columnIndex);
        if (obj == null) return null;
        if (type.isInstance(obj)) return type.cast(obj);
        throw new SQLException("Cannot convert " + obj.getClass().getName() + " to " + type.getName(), "22018");
    }

    @Override
    public <T> T getObject(String columnLabel, Class<T> type) throws SQLException {
        return getObject(findColumn(columnLabel), type);
    }

    @Override public String getString(String columnLabel) throws SQLException { return getString(findColumn(columnLabel)); }
    @Override public boolean getBoolean(String columnLabel) throws SQLException { return getBoolean(findColumn(columnLabel)); }
    @Override public byte getByte(String columnLabel) throws SQLException { return getByte(findColumn(columnLabel)); }
    @Override public short getShort(String columnLabel) throws SQLException { return getShort(findColumn(columnLabel)); }
    @Override public int getInt(String columnLabel) throws SQLException { return getInt(findColumn(columnLabel)); }
    @Override public long getLong(String columnLabel) throws SQLException { return getLong(findColumn(columnLabel)); }
    @Override public float getFloat(String columnLabel) throws SQLException { return getFloat(findColumn(columnLabel)); }
    @Override public double getDouble(String columnLabel) throws SQLException { return getDouble(findColumn(columnLabel)); }
    @Override @Deprecated public BigDecimal getBigDecimal(String columnLabel, int scale) throws SQLException { return getBigDecimal(findColumn(columnLabel), scale); }
    @Override public BigDecimal getBigDecimal(String columnLabel) throws SQLException { return getBigDecimal(findColumn(columnLabel)); }
    @Override public byte[] getBytes(String columnLabel) throws SQLException { return getBytes(findColumn(columnLabel)); }
    @Override public Date getDate(String columnLabel) throws SQLException { return getDate(findColumn(columnLabel)); }
    @Override public Time getTime(String columnLabel) throws SQLException { return getTime(findColumn(columnLabel)); }
    @Override public Timestamp getTimestamp(String columnLabel) throws SQLException { return getTimestamp(findColumn(columnLabel)); }
    @Override public Object getObject(String columnLabel) throws SQLException { return getObject(findColumn(columnLabel)); }
    @Override public Date getDate(int columnIndex, Calendar cal) throws SQLException { return getDate(columnIndex); }
    @Override public Date getDate(String columnLabel, Calendar cal) throws SQLException { return getDate(findColumn(columnLabel)); }
    @Override public Time getTime(int columnIndex, Calendar cal) throws SQLException { return getTime(columnIndex); }
    @Override public Time getTime(String columnLabel, Calendar cal) throws SQLException { return getTime(findColumn(columnLabel)); }
    @Override public Timestamp getTimestamp(int columnIndex, Calendar cal) throws SQLException { return getTimestamp(columnIndex); }
    @Override public Timestamp getTimestamp(String columnLabel, Calendar cal) throws SQLException { return getTimestamp(findColumn(columnLabel)); }

    @Override
    public InputStream getBinaryStream(int columnIndex) throws SQLException {
        if (cell(columnIndex) instanceof FfiValue.Lob lob) {
            return TrixLobSupport.stream(lobSource(lob), 0, lob.length);
        }
        byte[] bytes = getBytes(columnIndex);
        return bytes == null ? null : new ByteArrayInputStream(bytes);
    }

    @Override public InputStream getBinaryStream(String columnLabel) throws SQLException { return getBinaryStream(findColumn(columnLabel)); }

    @Override
    public Reader getCharacterStream(int columnIndex) throws SQLException {
        if (cell(columnIndex) instanceof FfiValue.Lob lob) {
            return TrixLobSupport.reader(lobSource(lob));
        }
        String s = getString(columnIndex);
        return s == null ? null : new StringReader(s);
    }

    @Override public Reader getCharacterStream(String columnLabel) throws SQLException { return getCharacterStream(findColumn(columnLabel)); }
    @Override public Reader getNCharacterStream(int columnIndex) throws SQLException { return getCharacterStream(columnIndex); }
    @Override public Reader getNCharacterStream(String columnLabel) throws SQLException { return getCharacterStream(findColumn(columnLabel)); }
    @Override public String getNString(int columnIndex) throws SQLException { return getString(columnIndex); }
    @Override public String getNString(String columnLabel) throws SQLException { return getString(findColumn(columnLabel)); }

    @Override
    public InputStream getAsciiStream(int columnIndex) throws SQLException {
        if (cell(columnIndex) instanceof FfiValue.Lob lob) {
            return TrixLobSupport.asciiStream(TrixLobSupport.reader(lobSource(lob)));
        }
        String s = getString(columnIndex);
        return s == null ? null : new ByteArrayInputStream(s.getBytes(StandardCharsets.US_ASCII));
    }

    @Override public InputStream getAsciiStream(String columnLabel) throws SQLException { return getAsciiStream(findColumn(columnLabel)); }

    @Override
    @Deprecated
    public InputStream getUnicodeStream(int columnIndex) throws SQLException {
        if (cell(columnIndex) instanceof FfiValue.Lob lob && lob.text) {
            return TrixLobSupport.stream(lobSource(lob), 0, lob.length);
        }
        String s = getString(columnIndex);
        return s == null ? null : new ByteArrayInputStream(s.getBytes(StandardCharsets.UTF_8));
    }

    @Override @Deprecated public InputStream getUnicodeStream(String columnLabel) throws SQLException { return getUnicodeStream(findColumn(columnLabel)); }

    @Override public SQLWarning getWarnings() throws SQLException { ensureOpen(); return null; }
    @Override public void clearWarnings() throws SQLException { ensureOpen(); }
    @Override public String getCursorName() throws SQLException { throw TrixErrorMapper.unsupported("getCursorName"); }
    @Override public ResultSetMetaData getMetaData() throws SQLException { ensureOpen(); return metaData; }
    @Override public Statement getStatement() throws SQLException { ensureOpen(); return statement; }
    @Override public boolean isClosed() { return closed; }
    @Override public int getType() throws SQLException { ensureOpen(); return TYPE_FORWARD_ONLY; }
    @Override public int getConcurrency() throws SQLException { ensureOpen(); return CONCUR_READ_ONLY; }
    @Override public int getHoldability() throws SQLException { ensureOpen(); return HOLD_CURSORS_OVER_COMMIT; }
    @Override public int getRow() throws SQLException { ensureOpen(); return !onRow ? 0 : totalRowsRead; }
    @Override public boolean isBeforeFirst() throws SQLException { ensureOpen(); return totalRowsRead == 0 && !onRow; }
    @Override public boolean isAfterLast() throws SQLException { ensureOpen(); return eof && !onRow && totalRowsRead > 0; }
    @Override public boolean isFirst() throws SQLException { ensureOpen(); return totalRowsRead == 1 && onRow; }
    @Override public boolean isLast() throws SQLException { throw TrixErrorMapper.unsupported("isLast on TYPE_FORWARD_ONLY"); }

    @Override
    public void setFetchDirection(int direction) throws SQLException {
        ensureOpen();
        if (direction != FETCH_FORWARD) {
            throw TrixErrorMapper.unsupported("fetchDirection=" + direction);
        }
    }

    @Override public int getFetchDirection() throws SQLException { ensureOpen(); return FETCH_FORWARD; }

    @Override
    public void setFetchSize(int rows) throws SQLException {
        ensureOpen();
        if (rows < 0) throw new SQLException("fetchSize must be >= 0", "22023");
        if (rows > 0) this.fetchSize = rows;
    }

    @Override public int getFetchSize() throws SQLException { ensureOpen(); return fetchSize; }

    @Override public void beforeFirst() throws SQLException { throw TrixErrorMapper.unsupported("beforeFirst"); }
    @Override public void afterLast() throws SQLException { throw TrixErrorMapper.unsupported("afterLast"); }
    @Override public boolean first() throws SQLException { throw TrixErrorMapper.unsupported("first"); }
    @Override public boolean last() throws SQLException { throw TrixErrorMapper.unsupported("last"); }
    @Override public boolean absolute(int row) throws SQLException { throw TrixErrorMapper.unsupported("absolute"); }
    @Override public boolean relative(int rows) throws SQLException { throw TrixErrorMapper.unsupported("relative"); }
    @Override public boolean previous() throws SQLException { throw TrixErrorMapper.unsupported("previous"); }
    @Override public boolean rowUpdated() { return false; }
    @Override public boolean rowInserted() { return false; }
    @Override public boolean rowDeleted() { return false; }
    @Override public void insertRow() throws SQLException { throw TrixErrorMapper.unsupported("insertRow"); }
    @Override public void updateRow() throws SQLException { throw TrixErrorMapper.unsupported("updateRow"); }
    @Override public void deleteRow() throws SQLException { throw TrixErrorMapper.unsupported("deleteRow"); }
    @Override public void refreshRow() throws SQLException { throw TrixErrorMapper.unsupported("refreshRow"); }
    @Override public void cancelRowUpdates() throws SQLException { throw TrixErrorMapper.unsupported("cancelRowUpdates"); }
    @Override public void moveToInsertRow() throws SQLException { throw TrixErrorMapper.unsupported("moveToInsertRow"); }
    @Override public void moveToCurrentRow() throws SQLException { throw TrixErrorMapper.unsupported("moveToCurrentRow"); }

    @Override public Object getObject(int columnIndex, Map<String, Class<?>> map) throws SQLException { throw TrixErrorMapper.unsupported("type maps"); }
    @Override public Object getObject(String columnLabel, Map<String, Class<?>> map) throws SQLException { throw TrixErrorMapper.unsupported("type maps"); }
    @Override public Ref getRef(int columnIndex) throws SQLException { throw TrixErrorMapper.unsupported("Ref"); }
    @Override public Ref getRef(String columnLabel) throws SQLException { throw TrixErrorMapper.unsupported("Ref"); }
    @Override
    public Blob getBlob(int columnIndex) throws SQLException {
        if (cell(columnIndex) instanceof FfiValue.Lob lob) {
            return TrixLobSupport.blob(lobSource(lob));
        }
        byte[] bytes = getBytes(columnIndex);
        return bytes == null ? null : TrixLobSupport.blob(bytes);
    }
    @Override public Blob getBlob(String columnLabel) throws SQLException { return getBlob(findColumn(columnLabel)); }
    @Override
    public Clob getClob(int columnIndex) throws SQLException {
        if (cell(columnIndex) instanceof FfiValue.Lob lob) {
            return TrixLobSupport.nclob(lobSource(lob));
        }
        String text = getString(columnIndex);
        return text == null ? null : TrixLobSupport.clob(text);
    }
    @Override public Clob getClob(String columnLabel) throws SQLException { return getClob(findColumn(columnLabel)); }
    @Override
    public NClob getNClob(int columnIndex) throws SQLException {
        if (cell(columnIndex) instanceof FfiValue.Lob lob) {
            return TrixLobSupport.nclob(lobSource(lob));
        }
        String text = getString(columnIndex);
        return text == null ? null : TrixLobSupport.nclob(text);
    }
    @Override public NClob getNClob(String columnLabel) throws SQLException { return getNClob(findColumn(columnLabel)); }
    @Override public Array getArray(int columnIndex) throws SQLException { throw TrixErrorMapper.unsupported("Array"); }
    @Override public Array getArray(String columnLabel) throws SQLException { throw TrixErrorMapper.unsupported("Array"); }
    @Override public URL getURL(int columnIndex) throws SQLException { throw TrixErrorMapper.unsupported("URL"); }
    @Override public URL getURL(String columnLabel) throws SQLException { throw TrixErrorMapper.unsupported("URL"); }
    @Override public RowId getRowId(int columnIndex) throws SQLException { throw TrixErrorMapper.unsupported("RowId"); }
    @Override public RowId getRowId(String columnLabel) throws SQLException { throw TrixErrorMapper.unsupported("RowId"); }
    @Override public SQLXML getSQLXML(int columnIndex) throws SQLException { throw TrixErrorMapper.unsupported("SQLXML"); }
    @Override public SQLXML getSQLXML(String columnLabel) throws SQLException { throw TrixErrorMapper.unsupported("SQLXML"); }

    @Override public void updateNull(int columnIndex) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBoolean(int columnIndex, boolean x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateByte(int columnIndex, byte x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateShort(int columnIndex, short x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateInt(int columnIndex, int x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateLong(int columnIndex, long x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateFloat(int columnIndex, float x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateDouble(int columnIndex, double x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBigDecimal(int columnIndex, BigDecimal x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateString(int columnIndex, String x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBytes(int columnIndex, byte[] x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateDate(int columnIndex, Date x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateTime(int columnIndex, Time x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateTimestamp(int columnIndex, Timestamp x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateAsciiStream(int columnIndex, InputStream x, int length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBinaryStream(int columnIndex, InputStream x, int length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateCharacterStream(int columnIndex, Reader x, int length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateObject(int columnIndex, Object x, int scaleOrLength) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateObject(int columnIndex, Object x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateNull(String columnLabel) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBoolean(String columnLabel, boolean x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateByte(String columnLabel, byte x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateShort(String columnLabel, short x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateInt(String columnLabel, int x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateLong(String columnLabel, long x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateFloat(String columnLabel, float x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateDouble(String columnLabel, double x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBigDecimal(String columnLabel, BigDecimal x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateString(String columnLabel, String x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBytes(String columnLabel, byte[] x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateDate(String columnLabel, Date x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateTime(String columnLabel, Time x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateTimestamp(String columnLabel, Timestamp x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateAsciiStream(String columnLabel, InputStream x, int length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBinaryStream(String columnLabel, InputStream x, int length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateCharacterStream(String columnLabel, Reader reader, int length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateObject(String columnLabel, Object x, int scaleOrLength) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateObject(String columnLabel, Object x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateRef(int columnIndex, Ref x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateRef(String columnLabel, Ref x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBlob(int columnIndex, Blob x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBlob(String columnLabel, Blob x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateClob(int columnIndex, Clob x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateClob(String columnLabel, Clob x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateArray(int columnIndex, Array x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateArray(String columnLabel, Array x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateRowId(int columnIndex, RowId x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateRowId(String columnLabel, RowId x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateNString(int columnIndex, String nString) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateNString(String columnLabel, String nString) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateNClob(int columnIndex, NClob nClob) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateNClob(String columnLabel, NClob nClob) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateSQLXML(int columnIndex, SQLXML xmlObject) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateSQLXML(String columnLabel, SQLXML xmlObject) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateNCharacterStream(int columnIndex, Reader x, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateNCharacterStream(String columnLabel, Reader reader, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateAsciiStream(int columnIndex, InputStream x, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBinaryStream(int columnIndex, InputStream x, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateCharacterStream(int columnIndex, Reader x, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateAsciiStream(String columnLabel, InputStream x, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBinaryStream(String columnLabel, InputStream x, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateCharacterStream(String columnLabel, Reader reader, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBlob(int columnIndex, InputStream inputStream, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBlob(String columnLabel, InputStream inputStream, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateClob(int columnIndex, Reader reader, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateClob(String columnLabel, Reader reader, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateNClob(int columnIndex, Reader reader, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateNClob(String columnLabel, Reader reader, long length) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateNCharacterStream(int columnIndex, Reader x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateNCharacterStream(String columnLabel, Reader reader) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateAsciiStream(int columnIndex, InputStream x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBinaryStream(int columnIndex, InputStream x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateCharacterStream(int columnIndex, Reader x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateAsciiStream(String columnLabel, InputStream x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBinaryStream(String columnLabel, InputStream x) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateCharacterStream(String columnLabel, Reader reader) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBlob(int columnIndex, InputStream inputStream) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateBlob(String columnLabel, InputStream inputStream) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateClob(int columnIndex, Reader reader) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateClob(String columnLabel, Reader reader) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateNClob(int columnIndex, Reader reader) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }
    @Override public void updateNClob(String columnLabel, Reader reader) throws SQLException { throw TrixErrorMapper.unsupported("updatable ResultSet"); }

    @Override
    public <T> T unwrap(Class<T> iface) throws SQLException {
        if (iface.isInstance(this)) {
            return iface.cast(this);
        }
        throw new SQLException("Not a wrapper for " + iface.getName());
    }

    @Override
    public boolean isWrapperFor(Class<?> iface) {
        return iface.isInstance(this);
    }
}

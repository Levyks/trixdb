package io.trixdb.jdbc;

import io.trixdb.nativeffi.BatchOutcome;
import io.trixdb.nativeffi.FfiParam;
import io.trixdb.nativeffi.FfiValue;
import io.trixdb.nativeffi.ParamRow;
import io.trixdb.nativeffi.SqlTypeTag;
import io.trixdb.nativeffi.StatementDescription;
import io.trixdb.nativeffi.TrixCursor;
import io.trixdb.nativeffi.TrixError;
import io.trixdb.nativeffi.TrixExecution;
import io.trixdb.nativeffi.TrixPrepared;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.Reader;
import java.math.BigDecimal;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.sql.Array;
import java.sql.Blob;
import java.sql.Clob;
import java.sql.Date;
import java.sql.NClob;
import java.sql.ParameterMetaData;
import java.sql.PreparedStatement;
import java.sql.Ref;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.RowId;
import java.sql.SQLException;
import java.sql.SQLXML;
import java.sql.Time;
import java.sql.Timestamp;
import java.sql.Types;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Calendar;
import java.util.List;
import java.util.Optional;

/**
 * JDBC {@link PreparedStatement} backed by a native {@link TrixPrepared} handle.
 *
 * <p>All parameter setters and {@link #addBatch()} stay local to Java (zero JNI
 * calls until execution). Batch execution submits all queued parameter sets in
 * one native crossing via {@code executeBatchPrepared}.</p>
 */
public final class TrixPreparedStatement extends TrixStatement implements PreparedStatement {
    private final TrixPrepared prepared;
    private final StatementDescription description;
    private final boolean returnGeneratedKeys;
    private final FfiParam[] boundParams;
    private final List<ParamRow> paramBatch = new ArrayList<>();

    TrixPreparedStatement(
            TrixConnection connection,
            String sql,
            int fetchSize,
            boolean returnGeneratedKeys) throws SQLException {
        super(connection, fetchSize);
        this.returnGeneratedKeys = returnGeneratedKeys;
        try {
            this.prepared = connection.session().prepare(sql);
            this.description = this.prepared.describe();
            this.boundParams = new FfiParam[this.description.parameters().size()];
        } catch (TrixError err) {
            connection.handleError(err);
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    private void setParam(int parameterIndex, FfiParam param) throws SQLException {
        ensureOpen();
        if (parameterIndex < 1 || parameterIndex > boundParams.length) {
            throw new SQLException(
                    "Parameter index out of range: " + parameterIndex + " (count=" + boundParams.length + ")",
                    "07009");
        }
        boundParams[parameterIndex - 1] = param;
    }

    private List<FfiParam> snapshotParams() throws SQLException {
        List<FfiParam> snapshot = new ArrayList<>(boundParams.length);
        for (int i = 0; i < boundParams.length; i++) {
            FfiParam p = boundParams[i];
            if (p == null) {
                throw new SQLException("Parameter " + (i + 1) + " was not set", "07002");
            }
            snapshot.add(p);
        }
        return snapshot;
    }

    @Override
    public ResultSet executeQuery() throws SQLException {
        ensureOpen();
        clearCurrentResults();
        List<FfiParam> params = snapshotParams();
        try {
            TrixCursor cursor = connection.session().queryPrepared(prepared, params);
            currentResultSet = new TrixResultSet(this, cursor, fetchSize, maxRows, closeOnCompletion);
            return currentResultSet;
        } catch (TrixError err) {
            connection.handleError(err);
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    @Override
    public int executeUpdate() throws SQLException {
        return (int) executeLargeUpdate();
    }

    @Override
    public long executeLargeUpdate() throws SQLException {
        ensureOpen();
        clearCurrentResults();
        List<FfiParam> params = snapshotParams();
        try {
            TrixExecution exec = connection.session().executePrepared(prepared, params);
            boolean hasRs = applyExecution(exec, returnGeneratedKeys);
            if (hasRs) {
                clearCurrentResults();
                throw new SQLException("PreparedStatement returned a ResultSet from executeUpdate", "07000");
            }
            return currentUpdateCount;
        } catch (TrixError err) {
            connection.handleError(err);
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    @Override
    public boolean execute() throws SQLException {
        ensureOpen();
        clearCurrentResults();
        List<FfiParam> params = snapshotParams();
        try {
            TrixExecution exec = connection.session().executePrepared(prepared, params);
            return applyExecution(exec, returnGeneratedKeys);
        } catch (TrixError err) {
            connection.handleError(err);
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    @Override
    public void addBatch() throws SQLException {
        ensureOpen();
        paramBatch.add(new ParamRow(snapshotParams()));
    }

    @Override
    public void clearBatch() throws SQLException {
        ensureOpen();
        paramBatch.clear();
    }

    @Override
    public int[] executeBatch() throws SQLException {
        ensureOpen();
        clearCurrentResults();
        if (paramBatch.isEmpty()) {
            return new int[0];
        }
        List<ParamRow> batch = new ArrayList<>(paramBatch);
        paramBatch.clear();
        try {
            BatchOutcome outcome = connection.session().executeBatchPrepared(prepared, batch, true, 0);
            int[] counts = new int[batch.size()];
            // If each statement in the batch affected 1 row (common INSERT case), report 1 each;
            // otherwise report SUCCESS_NO_INFO when total affected != batch size.
            if (outcome.affected() == batch.size()) {
                Arrays.fill(counts, 1);
            } else if (batch.size() == 1) {
                counts[0] = (int) outcome.affected();
            } else {
                Arrays.fill(counts, SUCCESS_NO_INFO);
            }
            return counts;
        } catch (TrixError err) {
            connection.handleError(err);
            throw TrixErrorMapper.toBatchUpdateException(err, batch.size());
        }
    }

    @Override
    public void clearParameters() throws SQLException {
        ensureOpen();
        Arrays.fill(boundParams, null);
    }

    @Override
    public ResultSetMetaData getMetaData() throws SQLException {
        ensureOpen();
        if (description.columns().isEmpty()) {
            return null;
        }
        return new TrixResultSetMetaData(description.columns());
    }

    @Override
    public ParameterMetaData getParameterMetaData() throws SQLException {
        ensureOpen();
        return new TrixParameterMetaData(description.parameters());
    }

    @Override
    public void close() throws SQLException {
        if (closed) {
            return;
        }
        paramBatch.clear();
        try {
            super.close();
        } finally {
            prepared.close();
        }
    }

    @Override
    public void setNull(int parameterIndex, int sqlType) throws SQLException {
        ensureOpen();
        SqlTypeTag declared = declaredParamType(parameterIndex);
        SqlTypeTag tag = declared != null ? declared : TrixTypeCodec.sqlTypeToTag(sqlType);
        setParam(parameterIndex, new FfiParam(FfiValue.Null.INSTANCE, Optional.of(tag)));
    }

    private SqlTypeTag declaredParamType(int parameterIndex) {
        if (parameterIndex >= 1 && parameterIndex <= description.parameters().size()) {
            return description.parameters().get(parameterIndex - 1).typeTag().orElse(null);
        }
        return null;
    }

    @Override
    public void setNull(int parameterIndex, int sqlType, String typeName) throws SQLException {
        setNull(parameterIndex, sqlType);
    }

    @Override
    public void setBoolean(int parameterIndex, boolean x) throws SQLException {
        SqlTypeTag declared = declaredParamType(parameterIndex);
        if (declared == SqlTypeTag.DECIMAL || declared == SqlTypeTag.INT64 || declared == SqlTypeTag.UNSIGNED) {
            setParam(parameterIndex, new FfiParam(new FfiValue.Int64(x ? 1L : 0L), Optional.empty()));
        } else {
            setParam(parameterIndex, new FfiParam(new FfiValue.Bool(x), Optional.empty()));
        }
    }

    @Override
    public void setByte(int parameterIndex, byte x) throws SQLException {
        setParam(parameterIndex, new FfiParam(new FfiValue.Int64(x), Optional.empty()));
    }

    @Override
    public void setShort(int parameterIndex, short x) throws SQLException {
        setParam(parameterIndex, new FfiParam(new FfiValue.Int64(x), Optional.empty()));
    }

    @Override
    public void setInt(int parameterIndex, int x) throws SQLException {
        setParam(parameterIndex, new FfiParam(new FfiValue.Int64(x), Optional.empty()));
    }

    @Override
    public void setLong(int parameterIndex, long x) throws SQLException {
        setParam(parameterIndex, new FfiParam(new FfiValue.Int64(x), Optional.empty()));
    }

    @Override
    public void setFloat(int parameterIndex, float x) throws SQLException {
        setParam(parameterIndex, new FfiParam(new FfiValue.Float64(x), Optional.empty()));
    }

    @Override
    public void setDouble(int parameterIndex, double x) throws SQLException {
        setParam(parameterIndex, new FfiParam(new FfiValue.Float64(x), Optional.empty()));
    }

    @Override
    public void setBigDecimal(int parameterIndex, BigDecimal x) throws SQLException {
        if (x == null) {
            setNull(parameterIndex, Types.DECIMAL);
        } else {
            setParam(parameterIndex, new FfiParam(new FfiValue.Decimal(x.toPlainString()), Optional.empty()));
        }
    }

    @Override
    public void setString(int parameterIndex, String x) throws SQLException {
        if (x == null) {
            setNull(parameterIndex, Types.VARCHAR);
        } else {
            setParam(parameterIndex, new FfiParam(new FfiValue.Varchar(x), Optional.empty()));
        }
    }

    @Override
    public void setNString(int parameterIndex, String value) throws SQLException {
        setString(parameterIndex, value);
    }

    @Override
    public void setBytes(int parameterIndex, byte[] x) throws SQLException {
        if (x == null) {
            setNull(parameterIndex, Types.VARBINARY);
        } else {
            setParam(parameterIndex, new FfiParam(new FfiValue.Bytes(x.clone()), Optional.empty()));
        }
    }

    @Override
    public void setDate(int parameterIndex, Date x) throws SQLException {
        if (x == null) {
            setNull(parameterIndex, Types.DATE);
        } else {
            setParam(parameterIndex, TrixTypeCodec.toParam(x, Types.DATE));
        }
    }

    @Override
    public void setDate(int parameterIndex, Date x, Calendar cal) throws SQLException {
        setDate(parameterIndex, x);
    }

    @Override
    public void setTime(int parameterIndex, Time x) throws SQLException {
        if (x == null) {
            setNull(parameterIndex, Types.TIME);
        } else {
            setParam(parameterIndex, TrixTypeCodec.toParam(x, Types.TIME));
        }
    }

    @Override
    public void setTime(int parameterIndex, Time x, Calendar cal) throws SQLException {
        setTime(parameterIndex, x);
    }

    @Override
    public void setTimestamp(int parameterIndex, Timestamp x) throws SQLException {
        if (x == null) {
            setNull(parameterIndex, Types.TIMESTAMP);
        } else {
            setParam(parameterIndex, TrixTypeCodec.toParam(x, Types.TIMESTAMP));
        }
    }

    @Override
    public void setTimestamp(int parameterIndex, Timestamp x, Calendar cal) throws SQLException {
        setTimestamp(parameterIndex, x);
    }

    @Override
    public void setObject(int parameterIndex, Object x) throws SQLException {
        setParam(parameterIndex, TrixTypeCodec.toParam(x, null));
    }

    @Override
    public void setObject(int parameterIndex, Object x, int targetSqlType) throws SQLException {
        setParam(parameterIndex, TrixTypeCodec.toParam(x, targetSqlType));
    }

    @Override
    public void setObject(int parameterIndex, Object x, int targetSqlType, int scaleOrLength) throws SQLException {
        setParam(parameterIndex, TrixTypeCodec.toParam(x, targetSqlType));
    }

    @Override
    public void setBinaryStream(int parameterIndex, InputStream x, long length) throws SQLException {
        if (x == null) {
            setNull(parameterIndex, Types.VARBINARY);
            return;
        }
        setBytes(parameterIndex, readStream(x, length));
    }

    @Override public void setBinaryStream(int parameterIndex, InputStream x, int length) throws SQLException { setBinaryStream(parameterIndex, x, (long) length); }
    @Override public void setBinaryStream(int parameterIndex, InputStream x) throws SQLException { setBinaryStream(parameterIndex, x, -1L); }

    @Override
    public void setAsciiStream(int parameterIndex, InputStream x, long length) throws SQLException {
        if (x == null) {
            setNull(parameterIndex, Types.VARCHAR);
            return;
        }
        setString(parameterIndex, new String(readStream(x, length), StandardCharsets.US_ASCII));
    }

    @Override public void setAsciiStream(int parameterIndex, InputStream x, int length) throws SQLException { setAsciiStream(parameterIndex, x, (long) length); }
    @Override public void setAsciiStream(int parameterIndex, InputStream x) throws SQLException { setAsciiStream(parameterIndex, x, -1L); }

    @Override
    @Deprecated
    public void setUnicodeStream(int parameterIndex, InputStream x, int length) throws SQLException {
        if (x == null) {
            setNull(parameterIndex, Types.VARCHAR);
            return;
        }
        setString(parameterIndex, new String(readStream(x, length), StandardCharsets.UTF_8));
    }

    @Override
    public void setCharacterStream(int parameterIndex, Reader reader, long length) throws SQLException {
        if (reader == null) {
            setNull(parameterIndex, Types.VARCHAR);
            return;
        }
        setString(parameterIndex, readReader(reader, length));
    }

    @Override public void setCharacterStream(int parameterIndex, Reader reader, int length) throws SQLException { setCharacterStream(parameterIndex, reader, (long) length); }
    @Override public void setCharacterStream(int parameterIndex, Reader reader) throws SQLException { setCharacterStream(parameterIndex, reader, -1L); }
    @Override public void setNCharacterStream(int parameterIndex, Reader value, long length) throws SQLException { setCharacterStream(parameterIndex, value, length); }
    @Override public void setNCharacterStream(int parameterIndex, Reader value) throws SQLException { setCharacterStream(parameterIndex, value, -1L); }

    @Override public void setBlob(int parameterIndex, InputStream inputStream, long length) throws SQLException { setBinaryStream(parameterIndex, inputStream, length); }
    @Override public void setBlob(int parameterIndex, InputStream inputStream) throws SQLException { setBinaryStream(parameterIndex, inputStream, -1L); }
    @Override public void setClob(int parameterIndex, Reader reader, long length) throws SQLException { setCharacterStream(parameterIndex, reader, length); }
    @Override public void setClob(int parameterIndex, Reader reader) throws SQLException { setCharacterStream(parameterIndex, reader, -1L); }
    @Override public void setNClob(int parameterIndex, Reader reader, long length) throws SQLException { setCharacterStream(parameterIndex, reader, length); }
    @Override public void setNClob(int parameterIndex, Reader reader) throws SQLException { setCharacterStream(parameterIndex, reader, -1L); }

    @Override public void setRef(int parameterIndex, Ref x) throws SQLException { throw TrixErrorMapper.unsupported("Ref"); }
    @Override public void setBlob(int parameterIndex, Blob x) throws SQLException {
        if (x == null) setNull(parameterIndex, Types.BLOB);
        else setBytes(parameterIndex, x.getBytes(1, (int) x.length()));
    }
    @Override public void setClob(int parameterIndex, Clob x) throws SQLException {
        if (x == null) setNull(parameterIndex, Types.CLOB);
        else setString(parameterIndex, x.getSubString(1, (int) x.length()));
    }
    @Override public void setNClob(int parameterIndex, NClob value) throws SQLException { setClob(parameterIndex, value); }
    @Override public void setArray(int parameterIndex, Array x) throws SQLException { throw TrixErrorMapper.unsupported("Array"); }
    @Override public void setURL(int parameterIndex, URL x) throws SQLException {
        setString(parameterIndex, x == null ? null : x.toExternalForm());
    }
    @Override public void setRowId(int parameterIndex, RowId x) throws SQLException { throw TrixErrorMapper.unsupported("RowId"); }
    @Override public void setSQLXML(int parameterIndex, SQLXML xmlObject) throws SQLException { throw TrixErrorMapper.unsupported("SQLXML"); }

    private static byte[] readStream(InputStream in, long length) throws SQLException {
        try {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[8192];
            long remaining = length;
            while (remaining != 0) {
                int toRead = remaining < 0 ? buf.length : (int) Math.min(buf.length, remaining);
                int n = in.read(buf, 0, toRead);
                if (n < 0) break;
                out.write(buf, 0, n);
                if (remaining > 0) remaining -= n;
            }
            return out.toByteArray();
        } catch (IOException e) {
            throw new SQLException("Failed to read binary stream parameter", "HY000", e);
        }
    }

    private static String readReader(Reader reader, long length) throws SQLException {
        try {
            StringBuilder sb = new StringBuilder();
            char[] buf = new char[4096];
            long remaining = length;
            while (remaining != 0) {
                int toRead = remaining < 0 ? buf.length : (int) Math.min(buf.length, remaining);
                int n = reader.read(buf, 0, toRead);
                if (n < 0) break;
                sb.append(buf, 0, n);
                if (remaining > 0) remaining -= n;
            }
            return sb.toString();
        } catch (IOException e) {
            throw new SQLException("Failed to read character stream parameter", "HY000", e);
        }
    }
}

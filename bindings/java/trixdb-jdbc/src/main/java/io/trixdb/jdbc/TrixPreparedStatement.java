package io.trixdb.jdbc;

import io.trixdb.nativeffi.BatchOutcome;
import io.trixdb.nativeffi.ErrorCode;
import io.trixdb.nativeffi.ColumnDescriptor;
import io.trixdb.nativeffi.FfiRow;
import io.trixdb.nativeffi.FfiParam;
import io.trixdb.nativeffi.FfiValue;
import io.trixdb.nativeffi.ParamRow;
import io.trixdb.nativeffi.SqlTypeTag;
import io.trixdb.nativeffi.StatementDescription;
import io.trixdb.nativeffi.StatementKindTag;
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
    private TrixPrepared prepared;
    private final String sql;
    private final String directOnlySql;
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
        TrixPrepared handle = null;
        String fallback = null;
        StatementDescription desc;
        try {
            TrixTransportMetrics.prepareCall();
            handle = connection.session().prepare(sql);
            TrixTransportMetrics.describeCall();
            desc = handle.describe();
        } catch (TrixError err) {
            if (err.code() == ErrorCode.UNSUPPORTED
                    && err.message() != null
                    && err.message().toLowerCase(java.util.Locale.ROOT).contains("direct-only")) {
                // Direct-only statements (schema/account DDL and session
                // commands) are executed as text by TrixDB; they still need to
                // work through JDBC PreparedStatement with zero binds.
                fallback = sql;
                desc = new StatementDescription(
                        StatementKindTag.COMMAND, List.of(), List.of());
            } else {
                connection.handleError(err);
                throw TrixErrorMapper.toSqlException(err);
            }
        }
        this.sql = sql;
        this.prepared = handle;
        this.directOnlySql = fallback;
        this.description = desc;
        this.boundParams = new FfiParam[desc.parameters().size()];
    }

    @FunctionalInterface
    private interface PreparedCall<T> {
        T call(TrixPrepared handle) throws TrixError;
    }

    private <T> T withPrepared(PreparedCall<T> call) throws TrixError {
        try {
            return call.call(prepared);
        } catch (TrixError err) {
            if (directOnlySql != null || err.code() != ErrorCode.STALE_STATEMENT) {
                throw err;
            }
            TrixTransportMetrics.prepareCall();
            TrixPrepared fresh = connection.session().prepare(sql);
            TrixTransportMetrics.describeCall();
            StatementDescription freshDescription = fresh.describe();
            if (freshDescription.parameters().size() != boundParams.length) {
                TrixTransportMetrics.nativeCall();
                fresh.close();
                throw err;
            }
            TrixPrepared old = prepared;
            prepared = fresh;
            if (old != null) {
                TrixTransportMetrics.nativeCall();
                old.close();
            }
            return call.call(prepared);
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
        TrixCancellation.Scope scope = beginScope();
        try {
            TrixTransportMetrics.executeCall();
            TrixCursor cursor = directOnlySql != null
                    ? connection.session().queryWithCancel(scope.token(), directOnlySql, List.of())
                    : withPrepared(p -> connection.session()
                            .queryPreparedWithCancel(scope.token(), p, params));
            currentResultSet = new TrixResultSet(
                    this, cursor, fetchSize, maxRows, closeOnCompletion, scope);
            currentUpdateCount = -1L;
            return currentResultSet;
        } catch (TrixError err) {
            endScope(scope);
            connection.handleError(err);
            throw TrixErrorMapper.toSqlException(err);
        } catch (RuntimeException ex) {
            endScope(scope);
            throw ex;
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
        TrixCancellation.Scope scope = beginScope();
        try {
            TrixTransportMetrics.executeCall();
            TrixExecution exec = directOnlySql != null
                    ? connection.session().executeWithCancel(scope.token(), directOnlySql, List.of())
                    : withPrepared(p -> connection.session()
                            .executePreparedWithCancel(scope.token(), p, params));
            boolean hasRs = applyExecution(exec, returnGeneratedKeys, scope);
            if (hasRs) {
                clearCurrentResults();
                throw new SQLException("PreparedStatement returned a ResultSet from executeUpdate", "07000");
            }
            return currentUpdateCount;
        } catch (TrixError err) {
            endScope(scope);
            connection.handleError(err);
            throw TrixErrorMapper.toSqlException(err);
        } catch (RuntimeException ex) {
            endScope(scope);
            throw ex;
        }
    }

    @Override
    public boolean execute() throws SQLException {
        ensureOpen();
        clearCurrentResults();
        List<FfiParam> params = snapshotParams();
        TrixCancellation.Scope scope = beginScope();
        try {
            TrixTransportMetrics.executeCall();
            TrixExecution exec = directOnlySql != null
                    ? connection.session().executeWithCancel(scope.token(), directOnlySql, List.of())
                    : withPrepared(p -> connection.session()
                            .executePreparedWithCancel(scope.token(), p, params));
            return applyExecution(exec, returnGeneratedKeys, scope);
        } catch (TrixError err) {
            endScope(scope);
            connection.handleError(err);
            throw TrixErrorMapper.toSqlException(err);
        } catch (RuntimeException ex) {
            endScope(scope);
            throw ex;
        }
    }

    @Override
    public void addBatch() throws SQLException {
        ensureOpen();
        if (directOnlySql != null) {
            throw TrixErrorMapper.unsupported("batch for direct-only statements");
        }
        paramBatch.add(new ParamRow(snapshotParams()));
    }

    @Override
    public void clearBatch() throws SQLException {
        ensureOpen();
        paramBatch.clear();
    }

    @Override
    public int[] executeBatch() throws SQLException {
        long[] large = executeLargeBatch();
        int[] counts = new int[large.length];
        for (int i = 0; i < large.length; i++) {
            long count = large[i];
            if (count > Integer.MAX_VALUE) {
                counts[i] = SUCCESS_NO_INFO;
            } else {
                counts[i] = (int) count;
            }
        }
        return counts;
    }

    @Override
    public long[] executeLargeBatch() throws SQLException {
        ensureOpen();
        clearCurrentResults();
        if (paramBatch.isEmpty()) {
            return new long[0];
        }
        // Encode the queued snapshot synchronously without copying the list;
        // the list stays intact for stale-handle retry and is cleared in finally.
        List<ParamRow> batch = paramBatch;
        int batchSize = batch.size();
        TrixCancellation.Scope scope = beginScope();
        try {
            if (directOnlySql != null) {
                throw TrixErrorMapper.unsupported("batch for direct-only statements");
            }
            TrixTransportMetrics.executeCall();
            BatchOutcome outcome = withPrepared(p -> connection.session()
                    .executeBatchPreparedWithCancel(scope.token(), p, batch, true, 0));
            long[] exact = outcome.counts();
            if (exact.length != batchSize) {
                throw new SQLException(
                        "Native batch returned " + exact.length + " counts for " + batchSize + " commands",
                        "XX000");
            }
            if (returnGeneratedKeys && outcome.generatedId().isPresent()) {
                ColumnDescriptor keyCol = new ColumnDescriptor(
                        "GENERATED_KEY",
                        SqlTypeTag.INT64,
                        false,
                        Optional.empty(),
                        Optional.empty(),
                        Optional.empty(),
                        Optional.empty(),
                        List.of());
                generatedKeysResultSet = TrixResultSet.inMemory(
                        this,
                        List.of(keyCol),
                        List.of(new FfiRow(List.of(new FfiValue.Int64(outcome.generatedId().get())))));
            }
            return exact;
        } catch (TrixError err) {
            endScope(scope);
            connection.handleError(err);
            if (err.batchRow().isPresent()) {
                throw TrixErrorMapper.toBatchUpdateException(err, batchSize);
            }
            throw TrixErrorMapper.toSqlException(err);
        } catch (RuntimeException ex) {
            endScope(scope);
            throw ex;
        } finally {
            batch.clear();
            endScope(scope);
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
            if (prepared != null) {
                TrixTransportMetrics.nativeCall();
                prepared.close();
            }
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
        if (x == null) {
            setNull(parameterIndex, targetSqlType);
        } else {
            setParam(parameterIndex, TrixTypeCodec.toParam(x, targetSqlType));
        }
    }

    @Override
    public void setObject(int parameterIndex, Object x, int targetSqlType, int scaleOrLength) throws SQLException {
        setObject(parameterIndex, x, targetSqlType);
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

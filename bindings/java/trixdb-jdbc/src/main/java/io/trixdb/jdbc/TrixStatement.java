package io.trixdb.jdbc;

import io.trixdb.nativeffi.ColumnDescriptor;
import io.trixdb.nativeffi.ExecutionSummary;
import io.trixdb.nativeffi.FfiRow;
import io.trixdb.nativeffi.FfiValue;
import io.trixdb.nativeffi.MutationOutcome;
import io.trixdb.nativeffi.OutcomeKind;
import io.trixdb.nativeffi.SqlTypeTag;
import io.trixdb.nativeffi.TrixCursor;
import io.trixdb.nativeffi.TrixError;
import io.trixdb.nativeffi.TrixExecution;

import java.sql.BatchUpdateException;
import java.sql.Connection;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.SQLWarning;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;
import java.util.Optional;

/**
 * JDBC {@link Statement} implementation over a {@link TrixConnection}.
 */
public class TrixStatement implements Statement {
    protected final TrixConnection connection;
    protected int fetchSize;
    protected int maxRows;
    protected int queryTimeout;
    protected boolean closeOnCompletion;
    protected boolean closed;

    protected TrixResultSet currentResultSet;
    protected long currentUpdateCount = -1L;
    protected TrixResultSet generatedKeysResultSet;
    private final List<String> sqlBatch = new ArrayList<>();

    TrixStatement(TrixConnection connection, int fetchSize) {
        this.connection = connection;
        this.fetchSize = Math.max(1, fetchSize);
    }

    protected void ensureOpen() throws SQLException {
        if (closed) {
            throw TrixErrorMapper.closed("Statement");
        }
        connection.ensureOpen();
    }

    protected void clearCurrentResults() throws SQLException {
        if (currentResultSet != null) {
            currentResultSet.close();
            currentResultSet = null;
        }
        if (generatedKeysResultSet != null) {
            generatedKeysResultSet.close();
            generatedKeysResultSet = null;
        }
        currentUpdateCount = -1L;
    }

    protected boolean applyExecution(TrixExecution execution, boolean collectGeneratedKeys) throws SQLException {
        try {
            ExecutionSummary summary = execution.summary();
            if (summary.kind() == OutcomeKind.ROWS) {
                TrixCursor cursor = execution.takeCursor();
                if (cursor == null) {
                    throw new SQLException("Query execution did not produce a cursor", "XX000");
                }
                currentResultSet = new TrixResultSet(this, cursor, fetchSize, maxRows, closeOnCompletion);
                currentUpdateCount = -1L;
                return true;
            }
            if (summary.kind() == OutcomeKind.MUTATION) {
                MutationOutcome mutation = summary.mutation().orElse(null);
                currentUpdateCount = mutation != null ? mutation.affected() : 0L;
                if (collectGeneratedKeys && mutation != null) {
                    generatedKeysResultSet = buildGeneratedKeys(mutation);
                }
                return false;
            }
            currentUpdateCount = 0L;
            return false;
        } catch (TrixError err) {
            connection.handleError(err);
            throw TrixErrorMapper.toSqlException(err);
        } finally {
            execution.close();
        }
    }

    protected TrixResultSet buildGeneratedKeys(MutationOutcome mutation) {
        List<FfiRow> rows = new ArrayList<>();
        List<ColumnDescriptor> cols = new ArrayList<>();
        if (!mutation.outputs().isEmpty()) {
            for (int i = 0; i < mutation.outputs().size(); i++) {
                cols.add(new ColumnDescriptor(
                        "GENERATED_KEY_" + (i + 1),
                        SqlTypeTag.INT64,
                        true,
                        Optional.empty(),
                        Optional.empty(),
                        Optional.empty(),
                        Optional.empty(),
                        List.of()));
            }
            rows.add(new FfiRow(mutation.outputs()));
        } else if (mutation.generatedId().isPresent()) {
            cols.add(new ColumnDescriptor(
                    "GENERATED_KEY",
                    SqlTypeTag.INT64,
                    false,
                    Optional.empty(),
                    Optional.empty(),
                    Optional.empty(),
                    Optional.empty(),
                    List.of()));
            rows.add(new FfiRow(List.of(new FfiValue.Int64(mutation.generatedId().get()))));
        } else {
            cols.add(new ColumnDescriptor(
                    "GENERATED_KEY",
                    SqlTypeTag.INT64,
                    true,
                    Optional.empty(),
                    Optional.empty(),
                    Optional.empty(),
                    Optional.empty(),
                    List.of()));
        }
        return TrixResultSet.inMemory(this, cols, rows);
    }

    @Override
    public ResultSet executeQuery(String sql) throws SQLException {
        ensureOpen();
        clearCurrentResults();
        try {
            TrixCursor cursor = connection.session().query(sql, List.of());
            currentResultSet = new TrixResultSet(this, cursor, fetchSize, maxRows, closeOnCompletion);
            return currentResultSet;
        } catch (TrixError err) {
            connection.handleError(err);
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    @Override
    public int executeUpdate(String sql) throws SQLException {
        return (int) executeLargeUpdate(sql);
    }

    @Override
    public long executeLargeUpdate(String sql) throws SQLException {
        return executeLargeUpdate(sql, NO_GENERATED_KEYS);
    }

    @Override
    public int executeUpdate(String sql, int autoGeneratedKeys) throws SQLException {
        return (int) executeLargeUpdate(sql, autoGeneratedKeys);
    }

    @Override
    public long executeLargeUpdate(String sql, int autoGeneratedKeys) throws SQLException {
        ensureOpen();
        clearCurrentResults();
        try {
            TrixExecution exec = connection.session().execute(sql, List.of());
            boolean hasRs = applyExecution(exec, autoGeneratedKeys == RETURN_GENERATED_KEYS);
            if (hasRs) {
                clearCurrentResults();
                throw new SQLException("Statement returned a ResultSet from executeUpdate", "07000");
            }
            return currentUpdateCount;
        } catch (TrixError err) {
            connection.handleError(err);
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    @Override
    public int executeUpdate(String sql, int[] columnIndexes) throws SQLException {
        return executeUpdate(sql, RETURN_GENERATED_KEYS);
    }

    @Override
    public int executeUpdate(String sql, String[] columnNames) throws SQLException {
        return executeUpdate(sql, RETURN_GENERATED_KEYS);
    }

    @Override
    public boolean execute(String sql) throws SQLException {
        return execute(sql, NO_GENERATED_KEYS);
    }

    @Override
    public boolean execute(String sql, int autoGeneratedKeys) throws SQLException {
        ensureOpen();
        clearCurrentResults();
        try {
            TrixExecution exec = connection.session().execute(sql, List.of());
            return applyExecution(exec, autoGeneratedKeys == RETURN_GENERATED_KEYS);
        } catch (TrixError err) {
            connection.handleError(err);
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    @Override
    public boolean execute(String sql, int[] columnIndexes) throws SQLException {
        return execute(sql, RETURN_GENERATED_KEYS);
    }

    @Override
    public boolean execute(String sql, String[] columnNames) throws SQLException {
        return execute(sql, RETURN_GENERATED_KEYS);
    }

    @Override
    public void addBatch(String sql) throws SQLException {
        ensureOpen();
        sqlBatch.add(sql);
    }

    @Override
    public void clearBatch() throws SQLException {
        ensureOpen();
        sqlBatch.clear();
    }

    @Override
    public int[] executeBatch() throws SQLException {
        ensureOpen();
        clearCurrentResults();
        List<String> batch = new ArrayList<>(sqlBatch);
        sqlBatch.clear();
        int[] counts = new int[batch.size()];
        for (int i = 0; i < batch.size(); i++) {
            try {
                TrixExecution exec = connection.session().execute(batch.get(i), List.of());
                boolean hasRs = applyExecution(exec, false);
                if (hasRs) {
                    clearCurrentResults();
                    int[] prefix = new int[i];
                    System.arraycopy(counts, 0, prefix, 0, i);
                    throw new BatchUpdateException(
                            "Batch element " + i + " returned a ResultSet", "07000", 0, prefix);
                }
                counts[i] = (int) currentUpdateCount;
            } catch (TrixError err) {
                connection.handleError(err);
                int[] prefix = new int[i];
                System.arraycopy(counts, 0, prefix, 0, i);
                throw new BatchUpdateException(
                        err.message(), err.sqlState(), err.vendorCode(), prefix,
                        TrixErrorMapper.toSqlException(err));
            }
        }
        return counts;
    }

    @Override
    public void close() throws SQLException {
        if (closed) {
            return;
        }
        closed = true;
        sqlBatch.clear();
        try {
            clearCurrentResults();
        } finally {
            connection.unregisterStatement(this);
        }
    }

    @Override
    public void cancel() throws SQLException {
        if (!closed && !connection.isClosed()) {
            // Lock-free cancellation via TrixSession.cancel() (does not block behind execute)
            connection.session().cancel();
        }
    }

    @Override public ResultSet getResultSet() throws SQLException { ensureOpen(); return currentResultSet; }
    @Override public int getUpdateCount() throws SQLException { ensureOpen(); return (int) currentUpdateCount; }
    @Override public long getLargeUpdateCount() throws SQLException { ensureOpen(); return currentUpdateCount; }

    @Override
    public boolean getMoreResults() throws SQLException {
        return getMoreResults(CLOSE_CURRENT_RESULT);
    }

    @Override
    public boolean getMoreResults(int current) throws SQLException {
        ensureOpen();
        if (current != KEEP_CURRENT_RESULT && currentResultSet != null) {
            currentResultSet.close();
            currentResultSet = null;
        }
        currentUpdateCount = -1L;
        return false;
    }

    @Override
    public ResultSet getGeneratedKeys() throws SQLException {
        ensureOpen();
        if (generatedKeysResultSet != null) {
            return generatedKeysResultSet;
        }
        return TrixResultSet.inMemory(this, List.of(), List.of());
    }

    @Override public Connection getConnection() throws SQLException { ensureOpen(); return connection; }
    @Override public boolean isClosed() { return closed; }
    @Override public int getMaxFieldSize() throws SQLException { ensureOpen(); return 0; }
    @Override public void setMaxFieldSize(int max) throws SQLException { ensureOpen(); }
    @Override public int getMaxRows() throws SQLException { ensureOpen(); return maxRows; }

    @Override
    public void setMaxRows(int max) throws SQLException {
        ensureOpen();
        if (max < 0) throw new SQLException("maxRows must be >= 0", "22023");
        this.maxRows = max;
    }

    @Override public void setEscapeProcessing(boolean enable) throws SQLException { ensureOpen(); }
    @Override public int getQueryTimeout() throws SQLException { ensureOpen(); return queryTimeout; }
    @Override public void setQueryTimeout(int seconds) throws SQLException {
        ensureOpen();
        if (seconds < 0) throw new SQLException("queryTimeout must be >= 0", "22023");
        this.queryTimeout = seconds;
    }

    @Override public SQLWarning getWarnings() throws SQLException { ensureOpen(); return null; }
    @Override public void clearWarnings() throws SQLException { ensureOpen(); }
    @Override public void setCursorName(String name) throws SQLException { throw TrixErrorMapper.unsupported("setCursorName"); }
    @Override public void setFetchDirection(int direction) throws SQLException {
        ensureOpen();
        if (direction != ResultSet.FETCH_FORWARD) {
            throw TrixErrorMapper.unsupported("fetchDirection=" + direction);
        }
    }
    @Override public int getFetchDirection() throws SQLException { ensureOpen(); return ResultSet.FETCH_FORWARD; }
    @Override public void setFetchSize(int rows) throws SQLException {
        ensureOpen();
        if (rows < 0) throw new SQLException("fetchSize must be >= 0", "22023");
        if (rows > 0) this.fetchSize = rows;
    }
    @Override public int getFetchSize() throws SQLException { ensureOpen(); return fetchSize; }
    @Override public int getResultSetConcurrency() throws SQLException { ensureOpen(); return ResultSet.CONCUR_READ_ONLY; }
    @Override public int getResultSetType() throws SQLException { ensureOpen(); return ResultSet.TYPE_FORWARD_ONLY; }
    @Override public int getResultSetHoldability() throws SQLException { ensureOpen(); return ResultSet.HOLD_CURSORS_OVER_COMMIT; }
    @Override public void setPoolable(boolean poolable) throws SQLException { ensureOpen(); }
    @Override public boolean isPoolable() throws SQLException { ensureOpen(); return false; }
    @Override public void closeOnCompletion() throws SQLException { ensureOpen(); this.closeOnCompletion = true; }
    @Override public boolean isCloseOnCompletion() throws SQLException { ensureOpen(); return closeOnCompletion; }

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

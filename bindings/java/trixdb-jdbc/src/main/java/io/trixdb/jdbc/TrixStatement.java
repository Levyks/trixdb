package io.trixdb.jdbc;

import io.trixdb.nativeffi.ColumnDescriptor;
import io.trixdb.nativeffi.ExecutionSummary;
import io.trixdb.nativeffi.KeyRequest;
import io.trixdb.nativeffi.KeyRows;
import io.trixdb.nativeffi.MutationOutcome;
import io.trixdb.nativeffi.OutcomeKind;
import io.trixdb.nativeffi.SqlDialect;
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
    /** Keys of the last execution, when it was asked for them. */
    protected KeyRows generatedKeys;
    private SQLWarning warnings;
    private TrixResultSet generatedKeysResultSet;
    protected volatile TrixCancellation.Scope activeScope;
    private final List<TrixResultSet> keptResults = new ArrayList<>();
    private final List<String> sqlBatch = new ArrayList<>();
    private boolean poolable;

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
        List<TrixResultSet> toClose = new ArrayList<>(keptResults);
        keptResults.clear();
        if (currentResultSet != null) {
            toClose.add(currentResultSet);
            currentResultSet = null;
        }
        generatedKeys = null;
        warnings = null;
        if (generatedKeysResultSet != null) {
            toClose.add(generatedKeysResultSet);
            generatedKeysResultSet = null;
        }
        TrixCancellation.Scope scope = activeScope;
        activeScope = null;
        currentUpdateCount = -1L;
        SQLException failure = null;
        for (TrixResultSet rs : toClose) {
            try {
                rs.close();
            } catch (SQLException ex) {
                if (failure == null) {
                    failure = ex;
                } else {
                    failure.setNextException(ex);
                }
            }
        }
        if (scope != null && !scope.isClosed()) {
            scope.close();
        }
        if (failure != null) {
            throw failure;
        }
    }

    protected TrixCancellation.Scope beginScope() {
        TrixCancellation.Scope scope = new TrixCancellation.Scope(queryTimeout);
        activeScope = scope;
        return scope;
    }

    protected void endScope(TrixCancellation.Scope scope) {
        if (scope == null) {
            return;
        }
        if (activeScope == scope) {
            activeScope = null;
        }
        scope.close();
    }

    void releaseScope(TrixCancellation.Scope scope) {
        endScope(scope);
    }

    protected boolean applyExecution(
            TrixExecution execution,
            KeyRequest requestedKeys,
            TrixCancellation.Scope scope) throws SQLException {
        boolean keepScope = false;
        try {
            TrixTransportMetrics.nativeCall();
            ExecutionSummary summary = execution.summary();
            int raised = summary.status().warningCount();
            if (raised > 0) {
                // The engine counts warnings and keeps no text for them.
                warnings = new SQLWarning("The statement raised " + raised + " warning(s)", "01000");
            }
            if (summary.kind() == OutcomeKind.ROWS) {
                TrixTransportMetrics.nativeCall();
                TrixCursor cursor = execution.takeCursor();
                if (cursor == null) {
                    throw new SQLException("Query execution did not produce a cursor", "XX000");
                }
                currentResultSet = new TrixResultSet(
                        this, cursor, fetchSize, maxRows, closeOnCompletion, scope);
                currentUpdateCount = -1L;
                keepScope = true;
                return true;
            }
            if (summary.kind() == OutcomeKind.MUTATION) {
                MutationOutcome mutation = summary.mutation().orElse(null);
                currentUpdateCount = mutation != null ? mutation.affected() : 0L;
                if (mutation != null && !(requestedKeys instanceof KeyRequest.None)) {
                    generatedKeys = mutation.keys();
                }
                return false;
            }
            currentUpdateCount = 0L;
            return false;
        } catch (TrixError err) {
            connection.handleError(err);
            throw TrixErrorMapper.toSqlException(err);
        } finally {
            try {
                TrixTransportMetrics.nativeCall();
                execution.close();
            } finally {
                if (!keepScope) {
                    endScope(scope);
                }
            }
        }
    }

    /** The keys of the inserted rows, one row each, for {@link #getGeneratedKeys()}. */
    private TrixResultSet buildGeneratedKeys(KeyRows keys) {
        List<ColumnDescriptor> columns = keys.columns();
        // Connector/J calls the column GENERATED_KEY whatever it is called in
        // the table, and an empty result still has one column to describe.
        if (columns.isEmpty() || (connection.dialect() == SqlDialect.MY_SQL && columns.size() == 1)) {
            ColumnDescriptor key = columns.isEmpty() ? null : columns.get(0);
            columns = List.of(new ColumnDescriptor(
                    "GENERATED_KEY",
                    key == null ? SqlTypeTag.INT64 : key.typeTag(),
                    key == null || key.nullable(),
                    key == null ? Optional.empty() : key.precision(),
                    key == null ? Optional.empty() : key.scale(),
                    key == null ? Optional.empty() : key.maxLen(),
                    key == null ? Optional.empty() : key.unsignedBits(),
                    List.of()));
        }
        return TrixResultSet.inMemory(this, columns, keys.rows());
    }

    static KeyRequest keyRequest(int autoGeneratedKeys) throws SQLException {
        return switch (autoGeneratedKeys) {
            case NO_GENERATED_KEYS -> KeyRequest.None.INSTANCE;
            case RETURN_GENERATED_KEYS -> KeyRequest.Identity.INSTANCE;
            default -> throw new SQLException("Invalid autoGeneratedKeys: " + autoGeneratedKeys, "HY024");
        };
    }

    /** MySQL's protocol only reports the {@code AUTO_INCREMENT} column, so its driver ignores the names. */
    static KeyRequest keyRequest(SqlDialect dialect, String[] columnNames) {
        if (columnNames == null || columnNames.length == 0) {
            return KeyRequest.None.INSTANCE;
        }
        return dialect == SqlDialect.MY_SQL
                ? KeyRequest.Identity.INSTANCE
                : new KeyRequest.Named(List.of(columnNames));
    }

    static KeyRequest keyRequest(SqlDialect dialect, int[] columnIndexes) {
        if (columnIndexes == null || columnIndexes.length == 0) {
            return KeyRequest.None.INSTANCE;
        }
        return dialect == SqlDialect.MY_SQL
                ? KeyRequest.Identity.INSTANCE
                : new KeyRequest.Positions(columnIndexes);
    }

    @Override
    public ResultSet executeQuery(String sql) throws SQLException {
        ensureOpen();
        clearCurrentResults();
        TrixCancellation.Scope scope = beginScope();
        try {
            TrixTransportMetrics.executeCall();
            TrixCursor cursor = connection.session().queryWithCancel(scope.token(), sql, List.of());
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
        return executeLargeUpdate(sql, keyRequest(autoGeneratedKeys));
    }

    @Override
    public long executeLargeUpdate(String sql, int[] columnIndexes) throws SQLException {
        return executeLargeUpdate(sql, keyRequest(connection.dialect(), columnIndexes));
    }

    @Override
    public long executeLargeUpdate(String sql, String[] columnNames) throws SQLException {
        return executeLargeUpdate(sql, keyRequest(connection.dialect(), columnNames));
    }

    private long executeLargeUpdate(String sql, KeyRequest keys) throws SQLException {
        ensureOpen();
        clearCurrentResults();
        TrixCancellation.Scope scope = beginScope();
        try {
            TrixTransportMetrics.executeCall();
            TrixExecution exec = connection.session().executeWithCancel(scope.token(), sql, List.of(), keys);
            boolean hasRs = applyExecution(exec, keys, scope);
            if (hasRs) {
                clearCurrentResults();
                throw new SQLException("Statement returned a ResultSet from executeUpdate", "07000");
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
    public int executeUpdate(String sql, int[] columnIndexes) throws SQLException {
        return (int) executeLargeUpdate(sql, columnIndexes);
    }

    @Override
    public int executeUpdate(String sql, String[] columnNames) throws SQLException {
        return (int) executeLargeUpdate(sql, columnNames);
    }

    @Override
    public boolean execute(String sql) throws SQLException {
        return execute(sql, NO_GENERATED_KEYS);
    }

    @Override
    public boolean execute(String sql, int autoGeneratedKeys) throws SQLException {
        return execute(sql, keyRequest(autoGeneratedKeys));
    }

    private boolean execute(String sql, KeyRequest keys) throws SQLException {
        ensureOpen();
        clearCurrentResults();
        TrixCancellation.Scope scope = beginScope();
        try {
            TrixTransportMetrics.executeCall();
            TrixExecution exec = connection.session().executeWithCancel(scope.token(), sql, List.of(), keys);
            return applyExecution(exec, keys, scope);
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
    public boolean execute(String sql, int[] columnIndexes) throws SQLException {
        return execute(sql, keyRequest(connection.dialect(), columnIndexes));
    }

    @Override
    public boolean execute(String sql, String[] columnNames) throws SQLException {
        return execute(sql, keyRequest(connection.dialect(), columnNames));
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
        List<String> batch = new ArrayList<>(sqlBatch);
        sqlBatch.clear();
        long[] counts = new long[batch.size()];
        for (int i = 0; i < batch.size(); i++) {
            TrixCancellation.Scope scope = beginScope();
            try {
                TrixTransportMetrics.executeCall();
                TrixExecution exec = connection.session().executeWithCancel(
                        scope.token(), batch.get(i), List.of(), KeyRequest.None.INSTANCE);
                boolean hasRs = applyExecution(exec, KeyRequest.None.INSTANCE, scope);
                if (hasRs) {
                    clearCurrentResults();
                    long[] prefix = new long[i];
                    System.arraycopy(counts, 0, prefix, 0, i);
                    throw new TrixBatchUpdateException(
                            "Batch element " + i + " returned a ResultSet",
                            "07000",
                            0,
                            toIntCounts(prefix),
                            i,
                            0,
                            null);
                }
                counts[i] = currentUpdateCount;
            } catch (TrixError err) {
                endScope(scope);
                connection.handleError(err);
                long[] prefix = new long[i];
                System.arraycopy(counts, 0, prefix, 0, i);
                long committed = safeAutoCommit() ? i : 0L;
                throw new TrixBatchUpdateException(
                        err.message(),
                        err.sqlState(),
                        err.vendorCode(),
                        toIntCounts(prefix),
                        i,
                        committed,
                        TrixErrorMapper.toSqlException(err));
            } catch (SQLException ex) {
                endScope(scope);
                long[] prefix = new long[i];
                System.arraycopy(counts, 0, prefix, 0, i);
                long committed = safeAutoCommit() ? i : 0L;
                throw new TrixBatchUpdateException(
                        ex.getMessage(),
                        ex.getSQLState(),
                        ex.getErrorCode(),
                        toIntCounts(prefix),
                        i,
                        committed,
                        ex);
            } catch (RuntimeException ex) {
                endScope(scope);
                throw ex;
            }
        }
        return counts;
    }

    private boolean safeAutoCommit() {
        try {
            return connection.getAutoCommit();
        } catch (SQLException ex) {
            return false;
        }
    }

    private static int[] toIntCounts(long[] source) {
        int[] result = new int[source.length];
        for (int i = 0; i < source.length; i++) {
            if (source[i] > Integer.MAX_VALUE) {
                result[i] = SUCCESS_NO_INFO;
            } else {
                result[i] = (int) source[i];
            }
        }
        return result;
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
        if (closed || connection.isClosed()) {
            return;
        }
        TrixCancellation.Scope scope = activeScope;
        if (scope != null) {
            scope.cancel();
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
        switch (current) {
            case CLOSE_CURRENT_RESULT -> {
                if (currentResultSet != null) {
                    currentResultSet.close();
                    currentResultSet = null;
                }
            }
            case KEEP_CURRENT_RESULT -> {
                if (currentResultSet != null) {
                    keptResults.add(currentResultSet);
                    currentResultSet = null;
                }
            }
            case CLOSE_ALL_RESULTS -> {
                if (currentResultSet != null) {
                    currentResultSet.close();
                    currentResultSet = null;
                }
                for (TrixResultSet kept : keptResults) {
                    kept.close();
                }
                keptResults.clear();
            }
            default -> throw new SQLException("Invalid current result option: " + current, "HY000");
        }
        currentUpdateCount = -1L;
        return false;
    }

    @Override
    public ResultSet getGeneratedKeys() throws SQLException {
        ensureOpen();
        if (generatedKeysResultSet == null || generatedKeysResultSet.isClosed()) {
            generatedKeysResultSet = buildGeneratedKeys(
                    generatedKeys != null ? generatedKeys : new KeyRows(List.of(), List.of()));
        }
        return generatedKeysResultSet;
    }

    @Override public Connection getConnection() throws SQLException { ensureOpen(); return connection; }
    @Override public boolean isClosed() { return closed; }

    @Override
    public int getMaxFieldSize() throws SQLException {
        ensureOpen();
        return 0;
    }

    @Override
    public void setMaxFieldSize(int max) throws SQLException {
        ensureOpen();
        if (max < 0) {
            throw new SQLException("maxFieldSize must be >= 0", "22023");
        }
        if (max != 0) {
            throw TrixErrorMapper.unsupported("maxFieldSize truncation");
        }
    }

    @Override public int getMaxRows() throws SQLException { ensureOpen(); return maxRows; }

    @Override
    public void setMaxRows(int max) throws SQLException {
        ensureOpen();
        if (max < 0) throw new SQLException("maxRows must be >= 0", "22023");
        this.maxRows = max;
    }

    @Override
    public void setEscapeProcessing(boolean enable) throws SQLException {
        ensureOpen();
        if (enable) {
            throw TrixErrorMapper.unsupported("JDBC escape processing");
        }
        // Disabling escape processing is already TrixDB's behavior.
    }

    @Override public int getQueryTimeout() throws SQLException { ensureOpen(); return queryTimeout; }

    @Override
    public void setQueryTimeout(int seconds) throws SQLException {
        ensureOpen();
        if (seconds < 0) throw new SQLException("queryTimeout must be >= 0", "22023");
        this.queryTimeout = seconds;
    }

    @Override public SQLWarning getWarnings() throws SQLException { ensureOpen(); return warnings; }
    @Override public void clearWarnings() throws SQLException { ensureOpen(); warnings = null; }
    @Override public void setCursorName(String name) throws SQLException { throw TrixErrorMapper.unsupported("setCursorName"); }

    @Override
    public void setFetchDirection(int direction) throws SQLException {
        ensureOpen();
        if (direction != ResultSet.FETCH_FORWARD) {
            throw TrixErrorMapper.unsupported("fetchDirection=" + direction);
        }
    }

    @Override public int getFetchDirection() throws SQLException { ensureOpen(); return ResultSet.FETCH_FORWARD; }

    @Override
    public void setFetchSize(int rows) throws SQLException {
        ensureOpen();
        if (rows < 0) throw new SQLException("fetchSize must be >= 0", "22023");
        if (rows > 0) this.fetchSize = rows;
    }

    @Override public int getFetchSize() throws SQLException { ensureOpen(); return fetchSize; }
    @Override public int getResultSetConcurrency() throws SQLException { ensureOpen(); return ResultSet.CONCUR_READ_ONLY; }
    @Override public int getResultSetType() throws SQLException { ensureOpen(); return ResultSet.TYPE_FORWARD_ONLY; }
    @Override public int getResultSetHoldability() throws SQLException { ensureOpen(); return ResultSet.HOLD_CURSORS_OVER_COMMIT; }

    @Override
    public void setPoolable(boolean poolable) throws SQLException {
        ensureOpen();
        if (poolable) {
            throw TrixErrorMapper.unsupported("statement pooling");
        }
        this.poolable = false;
    }

    @Override public boolean isPoolable() throws SQLException { ensureOpen(); return poolable; }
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

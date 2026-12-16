package io.trixdb.flyway;

import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.concurrent.Callable;
import java.util.concurrent.TimeUnit;
import org.flywaydb.core.api.FlywayException;
import org.flywaydb.core.internal.database.base.Connection;
import org.flywaydb.core.internal.database.base.Schema;
import org.flywaydb.core.internal.database.base.Table;
import org.flywaydb.core.internal.jdbc.JdbcTemplate;

/**
 * TrixDB Flyway connection adapter.
 *
 * <p>The current schema comes from the TrixDB session's JDBC
 * {@code getSchema()} rather than Flyway's MySQL vendor query
 * {@code SELECT DATABASE()}, because TrixDB returns NULL for that scalar
 * query. Migration mutual exclusion uses an engine row lock held on a
 * dedicated connection, so implicit-commit DDL on the migration connection
 * cannot release the migration lock.</p>
 */
final class TrixFlywayConnection extends Connection<TrixFlywayDatabase> {
    private static final long LOCK_WAIT_BUDGET_SECONDS = 60L;

    private int externalLockDepth;

    TrixFlywayConnection(TrixFlywayDatabase database, java.sql.Connection connection) {
        super(database, connection);
    }

    @Override
    protected String getCurrentSchemaNameOrSearchPath() throws SQLException {
        return getJdbcConnection().getSchema();
    }

    @Override
    public void doChangeCurrentSchemaOrSearchPathTo(String schema) throws SQLException {
        if (schema == null || schema.isBlank()) {
            return;
        }
        java.sql.Connection jdbc = getJdbcConnection();
        String current = jdbc.getSchema();
        if (current != null && current.equalsIgnoreCase(schema)) {
            return;
        }
        jdbc.setSchema(schema);
    }

    @Override
    public Schema getSchema(String name) {
        return new TrixFlywaySchema(jdbcTemplate, database, name);
    }

    @Override
    public <T> T lock(Table table, Callable<T> callable) {
        if (externalLockDepth > 0) {
            externalLockDepth++;
            try {
                return callable.call();
            } catch (Exception e) {
                throw propagate(e);
            } finally {
                externalLockDepth--;
            }
        }

        java.sql.Connection lockConnection = null;
        boolean originalAutoCommit = true;
        boolean committed = false;
        try {
            lockConnection = database.openLockConnection();
            originalAutoCommit = lockConnection.getAutoCommit();
            lockConnection.setAutoCommit(true);
            String schemaName = table.getSchema() == null ? null : table.getSchema().getName();
            String lockTable = database.quote(schemaName, TrixFlywayDatabase.LOCK_TABLE);
            ensureLockRow(lockConnection, lockTable);
            lockConnection.setAutoCommit(false);
            acquireLockRow(lockConnection, lockTable, database.isOracleDialect());

            externalLockDepth = 1;
            T result = callable.call();
            lockConnection.commit();
            committed = true;
            return result;
        } catch (Exception e) {
            rollbackQuietly(lockConnection);
            throw propagate(e);
        } catch (Error e) {
            rollbackQuietly(lockConnection);
            throw e;
        } finally {
            externalLockDepth = 0;
            if (lockConnection != null) {
                try {
                    lockConnection.setAutoCommit(originalAutoCommit);
                } catch (SQLException ignored) {
                    // Connection is being closed anyway.
                }
                try {
                    lockConnection.close();
                } catch (SQLException ignored) {
                    // Best-effort close of the dedicated lock connection.
                }
            }
        }
    }

    private static RuntimeException propagate(Exception e) {
        if (e instanceof RuntimeException re) {
            return re;
        }
        return new FlywayException(e);
    }

    private static void rollbackQuietly(java.sql.Connection connection) {
        if (connection == null) {
            return;
        }
        try {
            if (!connection.getAutoCommit()) {
                connection.rollback();
            }
        } catch (SQLException ignored) {
            // Preserve the original failure.
        }
    }

    private static void ensureLockRow(java.sql.Connection lockConnection, String lockTable)
            throws SQLException {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(LOCK_WAIT_BUDGET_SECONDS);
        while (true) {
            try (Statement st = lockConnection.createStatement()) {
                try {
                    st.execute("CREATE TABLE " + lockTable + " (lock_id INT PRIMARY KEY)");
                } catch (SQLException e) {
                    if (!isTableAlreadyExists(e) && !isRetryableConcurrency(e)) {
                        throw e;
                    }
                }
            }
            boolean rowPresent = false;
            SQLException lookupError = null;
            try (Statement st = lockConnection.createStatement();
                 ResultSet rs = st.executeQuery(
                         "SELECT lock_id FROM " + lockTable + " WHERE lock_id = 1")) {
                rowPresent = rs.next();
            } catch (SQLException e) {
                if (!isMissingTable(e) && !isRetryableConcurrency(e)) {
                    throw e;
                }
                lookupError = e;
            }
            if (rowPresent) {
                return;
            }
            if (lookupError == null) {
                try (Statement st = lockConnection.createStatement()) {
                    st.executeUpdate("INSERT INTO " + lockTable + " (lock_id) VALUES (1)");
                    return;
                } catch (SQLException e) {
                    if (!isDuplicateKey(e) && !isRetryableConcurrency(e)) {
                        throw e;
                    }
                    if (isDuplicateKey(e) && !isRetryableConcurrency(e)) {
                        return;
                    }
                }
            }
            if (System.nanoTime() >= deadline) {
                throw lookupError != null
                        ? lookupError
                        : new SQLException(
                                "Timed out initializing TrixDB migration lock table " + lockTable,
                                "HY000");
            }
            try {
                Thread.sleep(50L);
            } catch (InterruptedException interrupted) {
                Thread.currentThread().interrupt();
                throw new SQLException(
                        "Interrupted while initializing TrixDB migration lock table", "HY000",
                        interrupted);
            }
        }
    }

    private static void acquireLockRow(
            java.sql.Connection lockConnection, String lockTable, boolean oracle)
            throws SQLException {
        String sql = "SELECT lock_id FROM " + lockTable + " WHERE lock_id = 1"
                + (oracle ? " FOR UPDATE WAIT 5" : " FOR UPDATE");
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(LOCK_WAIT_BUDGET_SECONDS);
        while (true) {
            try (PreparedStatement ps = lockConnection.prepareStatement(sql);
                 ResultSet rs = ps.executeQuery()) {
                if (!rs.next()) {
                    throw new SQLException(
                            "TrixDB migration lock row is missing in " + lockTable, "HY000");
                }
                return;
            } catch (SQLException e) {
                if (isLockTimeout(e) && System.nanoTime() < deadline) {
                    try {
                        lockConnection.rollback();
                    } catch (SQLException ignored) {
                        // Retry the lock acquisition in a fresh transaction.
                    }
                    try {
                        Thread.sleep(100L);
                    } catch (InterruptedException interrupted) {
                        Thread.currentThread().interrupt();
                        throw e;
                    }
                    continue;
                }
                throw e;
            }
        }
    }

    private static boolean isTableAlreadyExists(SQLException e) {
        String state = e.getSQLState();
        int code = e.getErrorCode();
        return "42S01".equals(state) || code == 1050 || code == 955
                || (e.getMessage() != null && e.getMessage().toLowerCase().contains("already exists"));
    }

    private static boolean isDuplicateKey(SQLException e) {
        String state = e.getSQLState();
        int code = e.getErrorCode();
        return "23000".equals(state) || code == 1 || code == 1062
                || (e.getMessage() != null && e.getMessage().toLowerCase().contains("duplicate"));
    }

    private static boolean isLockTimeout(SQLException e) {
        String state = e.getSQLState();
        int code = e.getErrorCode();
        if ("HY000".equals(state) && (code == 1205 || code == 30006)) {
            return true;
        }
        String message = e.getMessage();
        return message != null && message.toLowerCase().contains("lock wait timeout");
    }

    private static boolean isMissingTable(SQLException e) {
        String state = e.getSQLState();
        int code = e.getErrorCode();
        return "42S02".equals(state) || code == 1146 || code == 942;
    }

    private static boolean isRetryableConcurrency(SQLException e) {
        String state = e.getSQLState();
        int code = e.getErrorCode();
        if ("40001".equals(state) || "40P01".equals(state)) {
            return true;
        }
        if (code == 1213 || code == 8177 || code == 60) {
            return true;
        }
        String message = e.getMessage();
        return message != null && (message.toLowerCase().contains("serialization conflict")
                || message.toLowerCase().contains("deadlock"));
    }
}

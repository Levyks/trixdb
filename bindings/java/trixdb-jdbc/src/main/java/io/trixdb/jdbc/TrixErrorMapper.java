package io.trixdb.jdbc;

import io.trixdb.nativeffi.ErrorCode;
import io.trixdb.nativeffi.TrixError;

import java.sql.BatchUpdateException;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.SQLIntegrityConstraintViolationException;
import java.sql.SQLInvalidAuthorizationSpecException;
import java.sql.SQLNonTransientConnectionException;
import java.sql.SQLSyntaxErrorException;
import java.sql.SQLTimeoutException;
import java.sql.SQLTransactionRollbackException;

/**
 * Maps structured {@link TrixError} diagnostics to JDBC 4.3 {@link SQLException}
 * subclasses while preserving SQLState, vendor code, message, and native cause.
 */
public final class TrixErrorMapper {
    private TrixErrorMapper() {}

    public static SQLException toSqlException(TrixError err) {
        if (err == null) {
            return new SQLException("Unknown TrixDB native error", "HY000");
        }
        String msg = err.message();
        String state = err.sqlState();
        int vendor = err.vendorCode();
        ErrorCode code = err.code();

        return switch (code) {
            case UNIQUE_VIOLATION, NOT_NULL_VIOLATION, FOREIGN_KEY_VIOLATION, CHECK_VIOLATION ->
                    new SQLIntegrityConstraintViolationException(msg, state, vendor, err);
            case SYNTAX, TABLE_NOT_FOUND, TABLE_ALREADY_EXISTS, COLUMN_NOT_FOUND, INVALID_OBJECT ->
                    new SQLSyntaxErrorException(msg, state, vendor, err);
            case TYPE_MISMATCH, OUT_OF_RANGE, NUMERIC_OVERFLOW, VALUE_TOO_LONG,
                    DIVISION_BY_ZERO, INVALID_NUMBER, INVALID_TEMPORAL ->
                    new SQLDataException(msg, state, vendor, err);
            case SERIALIZATION_CONFLICT, DEADLOCK_DETECTED ->
                    new SQLTransactionRollbackException(msg, state, vendor, err);
            case LOCK_WAIT_TIMEOUT, CANCELLED ->
                    new SQLTimeoutException(msg, state, vendor, err);
            case AUTHENTICATION_FAILED, INSUFFICIENT_PRIVILEGES ->
                    new SQLInvalidAuthorizationSpecException(msg, state, vendor, err);
            case UNSUPPORTED ->
                    new SQLFeatureNotSupportedException(msg, state, vendor, err);
            case HANDLE_CLOSED, SESSION_INVALIDATED, SESSION_POISONED,
                    COMMIT_OUTCOME_UNKNOWN, RECOVERY_REQUIRED, WRONG_ENGINE ->
                    new SQLNonTransientConnectionException(msg, state, vendor, err);
            default -> bySqlStateClass(msg, state, vendor, err);
        };
    }

    /**
     * Vendor errors carry the vendor's own SQLSTATE; pick the JDBC subclass
     * from its class, as the JDBC specification and the vendor drivers do.
     */
    private static SQLException bySqlStateClass(String msg, String state, int vendor, TrixError err) {
        String stateClass = state == null || state.length() < 2 ? "" : state.substring(0, 2);
        return switch (stateClass) {
            case "22" -> new SQLDataException(msg, state, vendor, err);
            case "23" -> new SQLIntegrityConstraintViolationException(msg, state, vendor, err);
            case "42" -> new SQLSyntaxErrorException(msg, state, vendor, err);
            case "40" -> new SQLTransactionRollbackException(msg, state, vendor, err);
            case "08" -> new SQLNonTransientConnectionException(msg, state, vendor, err);
            case "0A" -> new SQLFeatureNotSupportedException(msg, state, vendor, err);
            default -> new SQLException(msg, state, vendor, err);
        };
    }

    public static BatchUpdateException toBatchUpdateException(TrixError err, int batchSize) {
        long[] rawCounts = err.batchCounts();
        int prefixLength = Math.min(rawCounts.length, batchSize);
        int[] updateCounts = new int[prefixLength];
        for (int i = 0; i < prefixLength; i++) {
            long count = rawCounts[i];
            if (count > Integer.MAX_VALUE) {
                updateCounts[i] = java.sql.Statement.SUCCESS_NO_INFO;
            } else {
                updateCounts[i] = (int) count;
            }
        }
        long failedRow = err.batchRow().orElse((long) prefixLength);
        long committedRows = err.batchCommitted().orElse(0L);
        return new TrixBatchUpdateException(
                err.message(),
                err.sqlState(),
                err.vendorCode(),
                updateCounts,
                failedRow,
                committedRows,
                toSqlException(err));
    }

    public static boolean poisonsConnection(TrixError err) {
        if (err == null) {
            return false;
        }
        return switch (err.code()) {
            case COMMIT_OUTCOME_UNKNOWN, RECOVERY_REQUIRED, SESSION_INVALIDATED, SESSION_POISONED -> true;
            default -> false;
        };
    }

    public static SQLFeatureNotSupportedException unsupported(String feature) {
        return new SQLFeatureNotSupportedException("TrixDB JDBC does not support: " + feature, "0A000");
    }

    public static SQLException closed(String resource) {
        return new SQLNonTransientConnectionException(resource + " is closed", "08003");
    }
}

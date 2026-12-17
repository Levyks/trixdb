package io.trixdb.jdbc;

import java.sql.BatchUpdateException;

/**
 * {@link BatchUpdateException} exposing the engine's structured batch failure
 * position and durability information.
 */
public final class TrixBatchUpdateException extends BatchUpdateException {
    private final long failedRowIndex;
    private final long committedRows;

    TrixBatchUpdateException(
            String message,
            String sqlState,
            int vendorCode,
            int[] updateCounts,
            long failedRowIndex,
            long committedRows,
            Throwable cause) {
        super(message, sqlState, vendorCode, updateCounts, cause);
        this.failedRowIndex = failedRowIndex;
        this.committedRows = committedRows;
    }

    /** Zero-based index of the input command that failed. */
    public long getFailedRowIndex() {
        return failedRowIndex;
    }

    /**
     * Leading input rows whose effects remain durable after the failure. For an
     * atomic batch this is zero even when earlier commands executed and their
     * counts are reported in {@link #getUpdateCounts()}.
     */
    public long getCommittedRows() {
        return committedRows;
    }
}

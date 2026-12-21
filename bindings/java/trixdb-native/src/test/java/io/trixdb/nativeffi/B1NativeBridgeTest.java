package io.trixdb.nativeffi;

import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.EnumSource;

import java.nio.file.Path;
import java.util.List;
import java.util.Optional;

import static org.junit.jupiter.api.Assertions.*;

/**
 * B1 acceptance test: real Java process opening memory and file databases,
 * binding two different keys on one prepared handle, observing typed NULL and
 * structured error, rolling back, committing, reopening, and closing on both
 * Oracle and MySQL profiles.
 */
class B1NativeBridgeTest {

    private static SessionOptions sessionOptions(SqlDialect dialect) {
        return new SessionOptions(
                dialect,
                Optional.empty(),
                Optional.empty(),
                Optional.of(false),
                false,
                Optional.empty(),
                Optional.empty(),
                false
        );
    }

    @Test
    void abiAndEngineVersionAreReported() {
        assertEquals(TrixNative.EXPECTED_ABI_VERSION, TrixNative.abiVersion());
        assertEquals(System.getProperty("project.version").replace("-SNAPSHOT", ""), TrixNative.engineVersion());
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void inMemoryVerticalSliceBothProfiles(SqlDialect dialect) {
        String ddl = dialect == SqlDialect.ORACLE
                ? "CREATE TABLE items (id NUMBER PRIMARY KEY, label VARCHAR2(64), amount NUMBER(12, 2))"
                : "CREATE TABLE items (id BIGINT PRIMARY KEY, label VARCHAR(64), amount DECIMAL(12, 2))";
        String insertSql = dialect == SqlDialect.ORACLE
                ? "INSERT INTO items (id, label, amount) VALUES (:1, :2, :3)"
                : "INSERT INTO items (id, label, amount) VALUES (?, ?, ?)";
        String selectSql = dialect == SqlDialect.ORACLE
                ? "SELECT id, label, amount FROM items WHERE id = :1"
                : "SELECT id, label, amount FROM items WHERE id = ?";

        try (TrixDatabase db = TrixNative.openInMemory();
             TrixSession s1 = db.connect(sessionOptions(dialect));
             TrixSession s2 = db.connect(sessionOptions(dialect))) {

            assertEquals(2L, db.activeSessions());

            try (TrixExecution ddlExec = s1.execute(ddl, List.of())) {
                assertEquals(OutcomeKind.COMMAND, ddlExec.summary().kind());
            }

            try (TrixPrepared insertStmt = s1.prepare(insertSql);
                 TrixPrepared selectStmt = s1.prepare(selectSql)) {

                StatementDescription insertDesc = insertStmt.describe();
                assertEquals(3, insertDesc.parameters().size());
                assertEquals(StatementKindTag.MUTATION, insertDesc.kind());

                StatementDescription selectDesc = selectStmt.describe();
                assertEquals(1, selectDesc.parameters().size());
                assertEquals(3, selectDesc.columns().size());
                assertEquals(StatementKindTag.QUERY, selectDesc.kind());

                // Insert row 1 with values
                try (TrixExecution exec = s1.executePrepared(insertStmt, List.of(
                        new FfiParam(new FfiValue.Int64(1L), Optional.empty()),
                        new FfiParam(new FfiValue.Varchar("widget"), Optional.empty()),
                        new FfiParam(new FfiValue.Decimal("19.95"), Optional.empty())
                ))) {
                    ExecutionSummary summary = exec.summary();
                    assertEquals(OutcomeKind.MUTATION, summary.kind());
                    assertTrue(summary.mutation().isPresent());
                    assertEquals(1L, summary.mutation().get().affected());
                }

                // Insert row 2 with typed NULLs
                try (TrixExecution exec = s1.executePrepared(insertStmt, List.of(
                        new FfiParam(new FfiValue.Int64(2L), Optional.empty()),
                        new FfiParam(FfiValue.Null.INSTANCE, Optional.of(SqlTypeTag.VARCHAR)),
                        new FfiParam(FfiValue.Null.INSTANCE, Optional.of(SqlTypeTag.DECIMAL))
                ))) {
                    assertEquals(1L, exec.summary().mutation().orElseThrow().affected());
                }

                // Before commit: s2 must not see uncommitted rows
                try (TrixCursor beforeCommit = s2.query("SELECT id FROM items", List.of())) {
                    RowBatch batch = beforeCommit.fetch(16, 65536L);
                    assertEquals(0, batch.rows().size());
                    assertTrue(batch.eof());
                }

                s1.commit();

                if (dialect == SqlDialect.MY_SQL) {
                    // MySQL defaults to REPEATABLE READ: s2 holds its transaction snapshot until it commits/rolls back
                    try (TrixCursor sameSnapshot = s2.query("SELECT id FROM items ORDER BY id", List.of())) {
                        assertEquals(0, sameSnapshot.fetch(16, 65536L).rows().size());
                    }
                    s2.commit();
                }

                // After commit (and snapshot refresh on MySQL REPEATABLE READ): s2 sees both committed rows
                try (TrixCursor afterCommit = s2.query("SELECT id FROM items ORDER BY id", List.of())) {
                    RowBatch batch = afterCommit.fetch(16, 65536L);
                    assertEquals(2, batch.rows().size());
                    assertTrue(batch.eof());
                }

                // Bind two different keys on one prepared handle
                try (TrixCursor c1 = s1.queryPrepared(selectStmt, List.of(
                        new FfiParam(new FfiValue.Int64(1L), Optional.empty())))) {
                    RowBatch b1 = c1.fetch(16, 65536L);
                    assertEquals(1, b1.rows().size());
                    assertEquals(new FfiValue.Varchar("widget"), b1.rows().get(0).values().get(1));
                    assertEquals(new FfiValue.Decimal("19.95"), b1.rows().get(0).values().get(2));
                }

                try (TrixCursor c2 = s1.queryPrepared(selectStmt, List.of(
                        new FfiParam(new FfiValue.Int64(2L), Optional.empty())))) {
                    RowBatch b2 = c2.fetch(16, 65536L);
                    assertEquals(1, b2.rows().size());
                    assertEquals(FfiValue.Null.INSTANCE, b2.rows().get(0).values().get(1));
                    assertEquals(FfiValue.Null.INSTANCE, b2.rows().get(0).values().get(2));
                }

                // Rollback a third insert
                try (TrixExecution exec = s1.executePrepared(insertStmt, List.of(
                        new FfiParam(new FfiValue.Int64(3L), Optional.empty()),
                        new FfiParam(new FfiValue.Varchar("rolled-back"), Optional.empty()),
                        new FfiParam(new FfiValue.Decimal("0.01"), Optional.empty())
                ))) {
                    assertEquals(1L, exec.summary().mutation().orElseThrow().affected());
                }
                s1.rollback();

                try (TrixCursor c3 = s1.queryPrepared(selectStmt, List.of(
                        new FfiParam(new FfiValue.Int64(3L), Optional.empty())))) {
                    RowBatch b3 = c3.fetch(16, 65536L);
                    assertEquals(0, b3.rows().size());
                    assertTrue(b3.eof());
                }

                // Observe a structured error (duplicate PK)
                TrixError err = assertThrows(TrixError.class, () -> s1.executePrepared(insertStmt, List.of(
                        new FfiParam(new FfiValue.Int64(1L), Optional.empty()),
                        new FfiParam(new FfiValue.Varchar("dup"), Optional.empty()),
                        new FfiParam(new FfiValue.Decimal("1.00"), Optional.empty())
                )));
                assertEquals(ErrorCode.UNIQUE_VIOLATION, err.code());
                assertEquals("23000", err.sqlState());
                assertEquals(dialect == SqlDialect.ORACLE ? 1 : 1062, err.vendorCode());
                assertFalse(err.message().isBlank());
            }

            s1.close();
            s2.close();
            assertEquals(0L, db.activeSessions());
            db.closeChecked();
            // Idempotent close
            db.closeChecked();
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void fileDatabasePersistsCommittedWritesAcrossReopen(SqlDialect dialect, @TempDir Path tempDir) {
        Path dbDir = tempDir.resolve("file-db-" + dialect.name().toLowerCase());
        String ddl = dialect == SqlDialect.ORACLE
                ? "CREATE TABLE notes (id NUMBER PRIMARY KEY, body VARCHAR2(64))"
                : "CREATE TABLE notes (id BIGINT PRIMARY KEY, body VARCHAR(64))";
        String insertSql = dialect == SqlDialect.ORACLE
                ? "INSERT INTO notes (id, body) VALUES (:1, :2)"
                : "INSERT INTO notes (id, body) VALUES (?, ?)";

        try (TrixDatabase db = TrixNative.openFile(dbDir);
             TrixSession s = db.connect(sessionOptions(dialect))) {
            s.execute(ddl, List.of()).close();
            try (TrixPrepared ins = s.prepare(insertSql)) {
                s.executePrepared(ins, List.of(
                        new FfiParam(new FfiValue.Int64(10L), Optional.empty()),
                        new FfiParam(new FfiValue.Varchar("persisted"), Optional.empty())
                )).close();
                s.commit();

                s.executePrepared(ins, List.of(
                        new FfiParam(new FfiValue.Int64(20L), Optional.empty()),
                        new FfiParam(new FfiValue.Varchar("aborted"), Optional.empty())
                )).close();
                s.rollback();
            }
            s.close();
            db.closeChecked();
        }

        // Reopen from disk
        try (TrixDatabase reopened = TrixNative.openFile(dbDir);
             TrixSession s = reopened.connect(sessionOptions(dialect));
             TrixCursor cursor = s.query("SELECT id, body FROM notes ORDER BY id", List.of())) {
            RowBatch batch = cursor.fetch(16, 65536L);
            assertEquals(1, batch.rows().size());
            assertEquals(new FfiValue.Int64(10L), batch.rows().get(0).values().get(0));
            assertEquals(new FfiValue.Varchar("persisted"), batch.rows().get(0).values().get(1));
            assertTrue(batch.eof());
        }
    }
}

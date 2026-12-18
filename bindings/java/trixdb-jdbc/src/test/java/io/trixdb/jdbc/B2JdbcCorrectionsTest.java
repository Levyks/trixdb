package io.trixdb.jdbc;

import io.trixdb.nativeffi.ErrorCode;
import io.trixdb.nativeffi.ErrorPhase;
import io.trixdb.nativeffi.RetryKind;
import io.trixdb.nativeffi.SqlDialect;
import io.trixdb.nativeffi.TrixError;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.EnumSource;

import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLTimeoutException;
import java.sql.SQLTransientConnectionException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.UUID;
import java.util.concurrent.atomic.AtomicReference;

import static org.junit.jupiter.api.Assertions.*;

/**
 * Regression suite for the JDBC corrections recorded in BINDINGS.md:
 * genuine batch receipts, failure accounting, per-execution cancellation and
 * timeout enforcement, lazy fetch errors, and poisoned connection fencing.
 */
class B2JdbcCorrectionsTest {

    @AfterEach
    void cleanup() {
        TrixDatabaseRegistry.defaultRegistry().closeAll();
    }

    private static String dialectText(SqlDialect dialect) {
        return dialect == SqlDialect.ORACLE ? "oracle" : "mysql";
    }

    private static String url(SqlDialect dialect) {
        return "jdbc:trixdb:mem:corrections-" + dialect + "-" + UUID.randomUUID()
                + "?dialect=" + dialectText(dialect) + "&keepAlive=true";
    }

    private static String bigint(SqlDialect dialect) {
        return dialect == SqlDialect.ORACLE ? "NUMBER" : "BIGINT";
    }

    private static String varchar(SqlDialect dialect, int len) {
        return dialect == SqlDialect.ORACLE ? "VARCHAR2(" + len + ")" : "VARCHAR(" + len + ")";
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void batchReturnsGenuinePerCommandCounts(SqlDialect dialect) throws Exception {
        try (Connection conn = DriverManager.getConnection(url(dialect));
             Statement st = conn.createStatement()) {
            st.execute("CREATE TABLE batch_counts (id " + bigint(dialect)
                    + " PRIMARY KEY, grp " + varchar(dialect, 8) + ")");
            st.executeUpdate("INSERT INTO batch_counts VALUES (1, 'a')");
            st.executeUpdate("INSERT INTO batch_counts VALUES (2, 'a')");
            st.executeUpdate("INSERT INTO batch_counts VALUES (3, 'b')");

            try (PreparedStatement ps = conn.prepareStatement(
                    "UPDATE batch_counts SET grp = ? WHERE grp = ?")) {
                // [2, 0]: first command updates two rows, second finds none.
                ps.setString(1, "z");
                ps.setString(2, "a");
                ps.addBatch();
                ps.setString(1, "z");
                ps.setString(2, "a");
                ps.addBatch();
                assertArrayEquals(new int[]{2, 0}, ps.executeBatch());
            }

            try (Statement check = conn.createStatement();
                 ResultSet rs = check.executeQuery(
                         "SELECT COUNT(*) FROM batch_counts WHERE grp = 'z'")) {
                assertTrue(rs.next());
                assertEquals(2, rs.getInt(1));
            }

            try (Statement reset = conn.createStatement()) {
                reset.executeUpdate("UPDATE batch_counts SET grp = 'a' WHERE grp = 'z'");
            }

            try (PreparedStatement ps = conn.prepareStatement(
                    "UPDATE batch_counts SET grp = ? WHERE grp = ?")) {
                // [0, 2]: first command finds none, second updates two rows.
                ps.setString(1, "y");
                ps.setString(2, "missing");
                ps.addBatch();
                ps.setString(1, "y");
                ps.setString(2, "a");
                ps.addBatch();
                assertArrayEquals(new int[]{0, 2}, ps.executeBatch());
            }

            try (PreparedStatement ps = conn.prepareStatement(
                    "UPDATE batch_counts SET grp = ? WHERE grp = ?")) {
                ps.setString(1, "q");
                ps.setString(2, "none");
                ps.addBatch();
                assertArrayEquals(new int[]{0}, ps.executeBatch());
            }
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void batchFailureReportsPositionCountsAndAtomicVisibility(SqlDialect dialect) throws Exception {
        String url = url(dialect);
        try (Connection writer = DriverManager.getConnection(url);
             Connection observer = DriverManager.getConnection(url);
             Statement st = writer.createStatement()) {
            st.execute("CREATE TABLE batch_fail (id " + bigint(dialect)
                    + " PRIMARY KEY, label " + varchar(dialect, 16) + ")");
            st.executeUpdate("INSERT INTO batch_fail VALUES (1, 'orig')");

            try (PreparedStatement ps = writer.prepareStatement(
                    "INSERT INTO batch_fail (id, label) VALUES (?, ?)")) {
                ps.setInt(1, 10);
                ps.setString(2, "ok-1");
                ps.addBatch();
                ps.setInt(1, 11);
                ps.setString(2, "ok-2");
                ps.addBatch();
                ps.setInt(1, 1);
                ps.setString(2, "duplicate");
                ps.addBatch();

                TrixBatchUpdateException bue = assertThrows(
                        TrixBatchUpdateException.class, ps::executeBatch);
                assertEquals("23000", bue.getSQLState());
                assertEquals(2L, bue.getFailedRowIndex());
                assertArrayEquals(new int[]{1, 1}, bue.getUpdateCounts());
                assertEquals(0L, bue.getCommittedRows());
                assertNotNull(bue.getCause());
                assertEquals("23000", ((SQLException) bue.getCause()).getSQLState());

                // Atomic rollback: neither the writer nor an independent observer
                // sees the two executed-but-undone prefix rows.
                try (Statement check = observer.createStatement();
                     ResultSet rs = check.executeQuery("SELECT id FROM batch_fail ORDER BY id")) {
                    assertTrue(rs.next());
                    assertEquals(1, rs.getInt(1));
                    assertFalse(rs.next());
                }

                // Connection remains usable after the atomic batch failure.
                ps.setInt(1, 10);
                ps.setString(2, "ok-1");
                ps.addBatch();
                ps.setInt(1, 11);
                ps.setString(2, "ok-2");
                ps.addBatch();
                ps.setInt(1, 12);
                ps.setString(2, "ok-3");
                ps.addBatch();
                assertArrayEquals(new int[]{1, 1, 1}, ps.executeBatch());
            }

            try (Statement check = observer.createStatement();
                 ResultSet rs = check.executeQuery("SELECT COUNT(*) FROM batch_fail")) {
                assertTrue(rs.next());
                assertEquals(4, rs.getInt(1));
            }
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void failedBatchInsideTransactionPreservesPriorWork(SqlDialect dialect) throws Exception {
        String url = url(dialect);
        try (Connection writer = DriverManager.getConnection(url);
             Connection observer = DriverManager.getConnection(url)) {
            try (Statement st = writer.createStatement()) {
                st.execute("CREATE TABLE batch_txn (id " + bigint(dialect) + " PRIMARY KEY)");
            }
            writer.setAutoCommit(false);
            try (Statement st = writer.createStatement()) {
                st.executeUpdate("INSERT INTO batch_txn VALUES (20)");
            }
            try (PreparedStatement ps = writer.prepareStatement(
                    "INSERT INTO batch_txn VALUES (?)")) {
                ps.setInt(1, 21);
                ps.addBatch();
                ps.setInt(1, 22);
                ps.addBatch();
                ps.setInt(1, 20); // duplicate in this uncommitted transaction
                ps.addBatch();
                TrixBatchUpdateException bue = assertThrows(
                        TrixBatchUpdateException.class, ps::executeBatch);
                assertEquals(2L, bue.getFailedRowIndex());
                assertArrayEquals(new int[]{1, 1}, bue.getUpdateCounts());
                assertEquals(0L, bue.getCommittedRows());
            }
            assertFalse(writer.getAutoCommit());
            writer.commit();

            try (Statement st = observer.createStatement();
                 ResultSet rs = st.executeQuery("SELECT id FROM batch_txn ORDER BY id")) {
                assertTrue(rs.next());
                assertEquals(20, rs.getInt(1));
                assertFalse(rs.next());
            }
        }
    }

    private static void createLargeTable(Connection conn, SqlDialect dialect, int rows) throws Exception {
        try (Statement st = conn.createStatement()) {
            st.execute("CREATE TABLE lk (n " + bigint(dialect) + " PRIMARY KEY)");
        }
        try (PreparedStatement ps = conn.prepareStatement("INSERT INTO lk VALUES (?)")) {
            for (int i = 0; i < rows; i++) {
                ps.setInt(1, i);
                ps.addBatch();
            }
            int[] counts = ps.executeBatch();
            assertEquals(rows, counts.length);
        }
    }

    /** ER_QUERY_INTERRUPTED (1317) and ORA-01013. */
    private static void assertInterrupted(SqlDialect dialect, SQLException error) {
        boolean mysql = dialect == SqlDialect.MY_SQL;
        assertEquals(mysql ? "70100" : "HY008", error.getSQLState());
        assertEquals(mysql ? 1317 : 1013, error.getErrorCode());
    }

    private static final String LONG_QUERY = "SELECT COUNT(*) FROM lk a, lk b, lk c";

    private static void runLongQuery(Statement st, AtomicReference<Throwable> failure) {
        try (ResultSet rs = st.executeQuery(LONG_QUERY)) {
            rs.next();
        } catch (Throwable t) {
            failure.set(t);
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void queryTimeoutAndCancellationAreBoundToActiveExecution(SqlDialect dialect) throws Exception {
        try (Connection conn = DriverManager.getConnection(url(dialect))) {
            createLargeTable(conn, dialect, 1200);

            try (Statement st = conn.createStatement()) {
                st.setQueryTimeout(1);
                long start = System.nanoTime();
                SQLTimeoutException timeout = assertThrows(SQLTimeoutException.class, () -> {
                    try (ResultSet rs = st.executeQuery(LONG_QUERY)) {
                        rs.next();
                    }
                });
                long elapsedMs = (System.nanoTime() - start) / 1_000_000L;
                assertInterrupted(dialect, timeout);
                assertTrue(elapsedMs >= 500, "timeout fired too early: " + elapsedMs + "ms");
                assertTrue(elapsedMs < 8000, "timeout did not interrupt promptly: " + elapsedMs + "ms");
            }

            // Connection is not poisoned by cancellation and can be reused.
            try (Statement st = conn.createStatement();
                 ResultSet rs = st.executeQuery("SELECT COUNT(*) FROM lk")) {
                assertTrue(rs.next());
                assertEquals(1200, rs.getInt(1));
            }
            assertTrue(conn.isValid(1));

            // Explicit cancel from another thread interrupts a blocked query.
            try (Statement active = conn.createStatement();
                 Statement idle = conn.createStatement()) {
                AtomicReference<Throwable> failure = new AtomicReference<>();
                Thread worker = new Thread(() -> runLongQuery(active, failure));
                worker.start();
                Thread.sleep(150);
                idle.cancel(); // idle statement must not cancel active work
                active.cancel();
                worker.join(5000);
                assertFalse(worker.isAlive(), "cancel did not interrupt the active query");
                assertInstanceOf(SQLTimeoutException.class, failure.get());
                assertInterrupted(dialect, (SQLException) failure.get());
            }

            // A stale/completed statement on the same connection cannot cancel
            // the statement that is genuinely executing now.
            try (Statement stale = conn.createStatement();
                 Statement active = conn.createStatement()) {
                stale.executeQuery("SELECT 1").close();
                AtomicReference<Throwable> failure = new AtomicReference<>();
                Thread worker = new Thread(() -> runLongQuery(active, failure));
                worker.start();
                Thread.sleep(150);
                stale.cancel();
                idleCancelNoop(stale);
                Thread.sleep(150);
                assertTrue(worker.isAlive(), "stale statement cancelled the active query");
                active.cancel();
                worker.join(5000);
                assertFalse(worker.isAlive());
                assertNotNull(failure.get());
            }

            // Cancellation racing completion never corrupts the connection.
            for (int i = 0; i < 8; i++) {
                try (Statement racer = conn.createStatement()) {
                    AtomicReference<Throwable> failure = new AtomicReference<>();
                    Thread worker = new Thread(() -> {
                        try (ResultSet rs = racer.executeQuery("SELECT COUNT(*) FROM lk a, lk b")) {
                            rs.next();
                        } catch (Throwable t) {
                            failure.set(t);
                        }
                    });
                    worker.start();
                    if ((i & 1) == 0) {
                        Thread.yield();
                    }
                    racer.cancel();
                    worker.join(5000);
                    assertFalse(worker.isAlive());
                    Throwable t = failure.get();
                    if (t != null) {
                        assertInstanceOf(SQLTimeoutException.class, t);
                        assertInterrupted(dialect, (SQLException) t);
                    }
                }
            }
            try (Statement st = conn.createStatement();
                 ResultSet rs = st.executeQuery("SELECT 1")) {
                assertTrue(rs.next());
                assertEquals(1, rs.getInt(1));
            }
        }
    }

    private static void idleCancelNoop(Statement st) throws SQLException {
        st.cancel();
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void disconnectRollsBackAndReleasesNativeResources(SqlDialect dialect) throws Exception {
        String url = url(dialect);
        try (Connection observer = DriverManager.getConnection(url)) {
            Connection writer = DriverManager.getConnection(url);
            writer.setAutoCommit(false);
            try (Statement st = writer.createStatement()) {
                st.execute("CREATE TABLE disconnect_t (id " + bigint(dialect) + " PRIMARY KEY)");
            }
            writer.setAutoCommit(false);
            try (Statement st = writer.createStatement()) {
                st.executeUpdate("INSERT INTO disconnect_t VALUES (1)");
            }
            writer.close();
            // Closed connection rejects further use and uncommitted work was discarded.
            assertTrue(writer.isClosed());
            assertThrows(SQLException.class, writer::createStatement);
            try (Statement st = observer.createStatement();
                 ResultSet rs = st.executeQuery("SELECT COUNT(*) FROM disconnect_t")) {
                assertTrue(rs.next());
                assertEquals(0, rs.getInt(1));
            }
            // Character view / rowid lifetime: early statement close with an open
            // ResultSet releases both statement and cursor without leaking a session.
            try (Connection conn = DriverManager.getConnection(url);
                 Statement st = conn.createStatement();
                 ResultSet rs = st.executeQuery("SELECT 1")) {
                assertTrue(rs.next());
            }
            TrixDatabaseRegistry.defaultRegistry().closeAll();
            for (int i = 0; i < 50; i++) {
                try (TrixEmbeddedDatabase db = TrixEmbeddedDatabase.inMemory()) {
                    try (Connection c = db.dataSource(dialect).getConnection();
                         Statement st = c.createStatement();
                         ResultSet rs = st.executeQuery(dialect == SqlDialect.ORACLE
                                 ? "SELECT 1 FROM DUAL" : "SELECT 1")) {
                        assertTrue(rs.next());
                    }
                    assertEquals(0L, db.activeSessions());
                }
            }
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void lazyFetchErrorPropagatesAndPoisonedConnectionIsFenced(SqlDialect dialect) throws Exception {
        try (Connection conn = DriverManager.getConnection(url(dialect));
             Statement st = conn.createStatement()) {
            st.execute("CREATE TABLE fetch_err (id " + bigint(dialect) + " PRIMARY KEY)");
            for (int i = 1; i <= 5; i++) {
                st.executeUpdate("INSERT INTO fetch_err VALUES (" + i + ")");
            }
            st.setFetchSize(2);
            // A data error raised by the third row only. MySQL division by zero
            // in a SELECT yields NULL with a warning, so MySQL overflows BIGINT
            // instead (error 1690, SQLSTATE 22003).
            String failing = dialect == SqlDialect.ORACLE
                    ? "1 / (id - 3)"
                    : "9223372036854775807 + (id - 2) * (id > 2)";
            try (ResultSet rs = st.executeQuery(
                    "SELECT id, " + failing + " FROM fetch_err ORDER BY id")) {
                assertTrue(rs.next());
                assertEquals(1, rs.getInt(1));
                assertTrue(rs.next());
                assertEquals(2, rs.getInt(1));
                SQLDataException error = assertThrows(SQLDataException.class, rs::next);
                assertNotNull(error.getSQLState());
            }

            // Data errors do not poison the connection.
            try (Statement check = conn.createStatement();
                 ResultSet rs = check.executeQuery("SELECT COUNT(*) FROM fetch_err")) {
                assertTrue(rs.next());
                assertEquals(5, rs.getInt(1));
            }

            // Simulate an unrecoverable reveal on the binding boundary and verify
            // ensureOpen/isValid fence the connection rather than returning it
            // to a pool as healthy.
            TrixConnection trix = conn.unwrap(TrixConnection.class);
            trix.handleError(new TrixError(
                    ErrorCode.SESSION_POISONED,
                    "08003",
                    0,
                    RetryKind.REOPEN_SESSION,
                    ErrorPhase.EXECUTE,
                    "poisoned session",
                    java.util.Optional.empty(),
                    java.util.Optional.empty(),
                    new long[0]));
            assertFalse(trix.isValid(1));
            SQLException fenced = assertThrows(SQLException.class, trix::createStatement);
            assertTrue(fenced.getMessage().contains("invalidated"), fenced.getMessage());
            assertTrue(TrixErrorMapper.poisonsConnection(new TrixError(
                    ErrorCode.SESSION_INVALIDATED, "08003", 0, RetryKind.REOPEN_SESSION,
                    ErrorPhase.EXECUTE, "invalidated", java.util.Optional.empty(),
                    java.util.Optional.empty(), new long[0])));
            assertFalse(TrixErrorMapper.poisonsConnection(new TrixError(
                    ErrorCode.UNIQUE_VIOLATION, "23000", 0, RetryKind.NEVER,
                    ErrorPhase.EXECUTE, "dup", java.util.Optional.empty(),
                    java.util.Optional.empty(), new long[0])));
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void lobViewsAreMaterializedAndConnectionCreationWorks(SqlDialect dialect) throws Exception {
        try (Connection conn = DriverManager.getConnection(url(dialect));
             Statement st = conn.createStatement()) {
            st.execute("CREATE TABLE lob_fixture (id " + bigint(dialect)
                    + " PRIMARY KEY, doc VARCHAR(64), payload " + (dialect == SqlDialect.ORACLE
                    ? "RAW(16)" : "VARBINARY(16)") + ")");
            try (PreparedStatement ps = conn.prepareStatement(
                    dialect == SqlDialect.ORACLE
                            ? "INSERT INTO lob_fixture VALUES (:1, :2, :3)"
                            : "INSERT INTO lob_fixture VALUES (?, ?, ?)")) {
                ps.setLong(1, 1L);
                ps.setString(2, "clob-text");
                ps.setBytes(3, new byte[] {1, 2, 3, 4});
                assertEquals(1, ps.executeUpdate());
            }
            try (ResultSet rs = st.executeQuery("SELECT id, doc, payload FROM lob_fixture")) {
                assertTrue(rs.next());
                java.sql.Clob clob = rs.getClob("doc");
                java.sql.NClob nclob = rs.getNClob("doc");
                java.sql.Blob blob = rs.getBlob("payload");
                assertNotNull(clob);
                assertNotNull(nclob);
                assertNotNull(blob);
                assertEquals("clob-text", clob.getSubString(1, (int) clob.length()));
                assertEquals("clob-text", nclob.getSubString(1, (int) nclob.length()));
                assertArrayEquals(new byte[] {1, 2, 3, 4}, blob.getBytes(1, (int) blob.length()));
                clob.free();
                nclob.free();
                blob.free();
            }
            java.sql.Clob createdClob = conn.createClob();
            java.sql.NClob createdNClob = conn.createNClob();
            java.sql.Blob createdBlob = conn.createBlob();
            assertEquals(0L, createdClob.length());
            assertEquals(0L, createdNClob.length());
            assertEquals(0L, createdBlob.length());
            createdClob.free();
            createdNClob.free();
            createdBlob.free();
        }
    }
}

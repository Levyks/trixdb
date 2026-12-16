package io.trixdb.jdbc;

import io.trixdb.nativeffi.SqlDialect;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.EnumSource;

import java.math.BigDecimal;
import java.nio.file.Path;
import java.sql.BatchUpdateException;
import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.Date;
import java.sql.Driver;
import java.sql.DriverManager;
import java.sql.ParameterMetaData;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.SQLIntegrityConstraintViolationException;
import java.sql.SQLSyntaxErrorException;
import java.sql.Savepoint;
import java.sql.Statement;
import java.sql.Timestamp;
import java.sql.Types;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.util.ArrayList;
import java.util.List;
import java.util.ServiceLoader;
import java.util.UUID;

import static org.junit.jupiter.api.Assertions.*;

/**
 * B2 acceptance test suite for the TrixDB embedded JDBC driver and DataSource.
 */
class B2JdbcDriverTest {

    @AfterEach
    void cleanupRegistry() {
        TrixDatabaseRegistry.defaultRegistry().closeAll();
    }

    @Test
    void driverIsDiscoverableViaServiceLoaderAndDriverManager() throws Exception {
        List<Driver> found = new ArrayList<>();
        for (Driver d : ServiceLoader.load(Driver.class)) {
            if (d instanceof TrixDriver) {
                found.add(d);
            }
        }
        assertFalse(found.isEmpty(), "TrixDriver must be registered in META-INF/services/java.sql.Driver");

        Driver driver = DriverManager.getDriver("jdbc:trixdb:mem:?dialect=mysql");
        assertInstanceOf(TrixDriver.class, driver);
        assertFalse(driver.acceptsURL("jdbc:mysql://localhost/test"));

        try (Connection conn = DriverManager.getConnection("jdbc:trixdb:mem:?dialect=mysql")) {
            DatabaseMetaData md = conn.getMetaData();
            assertEquals("TrixDB", md.getDatabaseProductName());
            assertEquals("TrixDB Embedded JDBC Driver", md.getDriverName());
            assertEquals(4, md.getJDBCMajorVersion());
            assertEquals(3, md.getJDBCMinorVersion());
            assertTrue(conn.isValid(1));
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void parameterMetadataTypesAndTypedNulls(SqlDialect dialect) throws Exception {
        String url = "jdbc:trixdb:mem:?dialect=" + (dialect == SqlDialect.ORACLE ? "oracle" : "mysql");
        String ddl = dialect == SqlDialect.ORACLE
                ? "CREATE TABLE typed_rows (id NUMBER PRIMARY KEY, name VARCHAR2(64), amount NUMBER(12,2), flag NUMBER(1), created_on DATE, updated_at TIMESTAMP(6), payload RAW(32))"
                : "CREATE TABLE typed_rows (id BIGINT PRIMARY KEY, name VARCHAR(64), amount DECIMAL(12,2), flag BOOLEAN, created_on DATE, updated_at TIMESTAMP(6), payload VARBINARY(32))";
        String insertSql = dialect == SqlDialect.ORACLE
                ? "INSERT INTO typed_rows VALUES (:1, :2, :3, :4, :5, :6, :7)"
                : "INSERT INTO typed_rows VALUES (?, ?, ?, ?, ?, ?, ?)";
        String selectSql = dialect == SqlDialect.ORACLE
                ? "SELECT id, name, amount, flag, created_on, updated_at, payload FROM typed_rows WHERE id = :1"
                : "SELECT id, name, amount, flag, created_on, updated_at, payload FROM typed_rows WHERE id = ?";

        try (TrixDataSource ds = new TrixDataSource(url);
             Connection conn = ds.getConnection();
             Statement st = conn.createStatement()) {
            st.execute(ddl);

            LocalDate date = LocalDate.of(2026, 6, 15);
            LocalDateTime ts = LocalDateTime.of(2026, 6, 15, 14, 30, 45, 123_456_000);
            byte[] payload = new byte[]{1, 2, 3, 4, 127};

            try (PreparedStatement ps = conn.prepareStatement(insertSql)) {
                ParameterMetaData pmd = ps.getParameterMetaData();
                assertEquals(7, pmd.getParameterCount());

                ps.setLong(1, 100L);
                ps.setString(2, "alpha");
                ps.setBigDecimal(3, new BigDecimal("12345.67"));
                ps.setBoolean(4, true);
                ps.setDate(5, Date.valueOf(date));
                ps.setTimestamp(6, Timestamp.valueOf(ts));
                ps.setBytes(7, payload);
                assertEquals(1, ps.executeUpdate());

                // Row with typed NULLs
                ps.clearParameters();
                ps.setLong(1, 101L);
                ps.setNull(2, Types.VARCHAR);
                ps.setNull(3, Types.DECIMAL);
                ps.setNull(4, Types.BOOLEAN);
                ps.setNull(5, Types.DATE);
                ps.setNull(6, Types.TIMESTAMP);
                ps.setNull(7, Types.VARBINARY);
                assertEquals(1, ps.executeUpdate());
            }

            try (PreparedStatement sel = conn.prepareStatement(selectSql)) {
                ResultSetMetaData psMd = sel.getMetaData();
                assertNotNull(psMd);
                assertEquals(7, psMd.getColumnCount());

                sel.setLong(1, 100L);
                try (ResultSet rs = sel.executeQuery()) {
                    assertTrue(rs.next());
                    assertEquals(100L, rs.getLong("id"));
                    assertFalse(rs.wasNull());
                    assertEquals("alpha", rs.getString("name"));
                    assertEquals(new BigDecimal("12345.67"), rs.getBigDecimal("amount"));
                    assertTrue(rs.getBoolean("flag"));
                    assertEquals(date, rs.getObject("created_on", LocalDate.class));
                    assertEquals(ts, rs.getObject("updated_at", LocalDateTime.class));
                    assertArrayEquals(payload, rs.getBytes("payload"));
                    assertFalse(rs.next());
                }

                sel.setLong(1, 101L);
                try (ResultSet rs = sel.executeQuery()) {
                    assertTrue(rs.next());
                    assertNull(rs.getString("name"));
                    assertTrue(rs.wasNull());
                    assertNull(rs.getBigDecimal("amount"));
                    assertTrue(rs.wasNull());
                    assertFalse(rs.getBoolean("flag"));
                    assertTrue(rs.wasNull());
                    assertNull(rs.getBytes("payload"));
                    assertTrue(rs.wasNull());
                }
            }
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void batchExecutionAndFailurePosition(SqlDialect dialect) throws Exception {
        String url = "jdbc:trixdb:mem:?dialect=" + (dialect == SqlDialect.ORACLE ? "oracle" : "mysql");
        String ddl = dialect == SqlDialect.ORACLE
                ? "CREATE TABLE batch_items (id NUMBER PRIMARY KEY, label VARCHAR2(32))"
                : "CREATE TABLE batch_items (id BIGINT PRIMARY KEY, label VARCHAR(32))";
        String ins = dialect == SqlDialect.ORACLE
                ? "INSERT INTO batch_items (id, label) VALUES (:1, :2)"
                : "INSERT INTO batch_items (id, label) VALUES (?, ?)";

        try (Connection conn = DriverManager.getConnection(url);
             Statement st = conn.createStatement()) {
            st.execute(ddl);

            try (PreparedStatement ps = conn.prepareStatement(ins)) {
                for (int i = 1; i <= 10; i++) {
                    ps.setInt(1, i);
                    ps.setString(2, "row-" + i);
                    ps.addBatch();
                }
                int[] counts = ps.executeBatch();
                assertEquals(10, counts.length);
                for (int c : counts) {
                    assertEquals(1, c);
                }

                // Batch that fails at index 2 (duplicate PK = 1)
                ps.setInt(1, 11);
                ps.setString(2, "ok-1");
                ps.addBatch();
                ps.setInt(1, 12);
                ps.setString(2, "ok-2");
                ps.addBatch();
                ps.setInt(1, 1); // duplicate!
                ps.setString(2, "dup");
                ps.addBatch();

                BatchUpdateException bue = assertThrows(BatchUpdateException.class, ps::executeBatch);
                assertEquals("23000", bue.getSQLState());
                assertEquals(2, bue.getUpdateCounts().length);
            }
        }
    }

    @Test
    void generatedKeysOnMysqlAutoIncrement() throws Exception {
        try (Connection conn = DriverManager.getConnection("jdbc:trixdb:mem:?dialect=mysql");
             Statement st = conn.createStatement()) {
            st.execute("CREATE TABLE orders (id BIGINT AUTO_INCREMENT PRIMARY KEY, customer VARCHAR(64))");
            try (PreparedStatement ps = conn.prepareStatement(
                    "INSERT INTO orders (customer) VALUES (?)", Statement.RETURN_GENERATED_KEYS)) {
                ps.setString(1, "Alice");
                assertEquals(1, ps.executeUpdate());
                try (ResultSet keys = ps.getGeneratedKeys()) {
                    assertTrue(keys.next());
                    assertEquals(1L, keys.getLong(1));
                }

                ps.setString(1, "Bob");
                assertEquals(1, ps.executeUpdate());
                try (ResultSet keys = ps.getGeneratedKeys()) {
                    assertTrue(keys.next());
                    assertEquals(2L, keys.getLong(1));
                }
            }
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void autocommitTransitionsSavepointsAndReadOnly(SqlDialect dialect) throws Exception {
        String dbName = "txn-test-" + dialect + "-" + UUID.randomUUID();
        String url = "jdbc:trixdb:mem:" + dbName + "?dialect=" + (dialect == SqlDialect.ORACLE ? "oracle" : "mysql");
        String ddl = dialect == SqlDialect.ORACLE
                ? "CREATE TABLE ledger (id NUMBER PRIMARY KEY, val VARCHAR2(32))"
                : "CREATE TABLE ledger (id BIGINT PRIMARY KEY, val VARCHAR(32))";

        try (Connection c1 = DriverManager.getConnection(url);
             Connection c2 = DriverManager.getConnection(url)) {
            // Initial autoCommit must be true per JDBC spec
            assertTrue(c1.getAutoCommit());
            assertThrows(SQLException.class, c1::commit);
            assertThrows(SQLException.class, c1::rollback);
            assertThrows(SQLException.class, c1::setSavepoint);

            try (Statement st = c1.createStatement()) {
                st.execute(ddl);
            }

            // Transition autoCommit true -> false
            c1.setAutoCommit(false);
            // Setting same value twice is a no-op
            c1.setAutoCommit(false);

            try (Statement st = c1.createStatement()) {
                st.executeUpdate("INSERT INTO ledger VALUES (1, 'base')");
                Savepoint sp1 = c1.setSavepoint("sp1");
                st.executeUpdate("INSERT INTO ledger VALUES (2, 'under-sp1')");

                // Foreign savepoint must be rejected
                assertThrows(SQLException.class, () -> c2.rollback(sp1));

                c1.rollback(sp1);
                c1.releaseSavepoint(sp1);

                // Transition autoCommit false -> true MUST commit pending work (row 1 only)
                c1.setAutoCommit(true);
            }

            try (Statement st2 = c2.createStatement();
                 ResultSet rs = st2.executeQuery("SELECT id FROM ledger ORDER BY id")) {
                assertTrue(rs.next());
                assertEquals(1, rs.getInt(1));
                assertFalse(rs.next());
            }

            // Read-only mode must reject writes
            c1.setReadOnly(true);
            assertTrue(c1.isReadOnly());
            try (Statement st = c1.createStatement()) {
                assertThrows(SQLException.class, () -> st.executeUpdate("INSERT INTO ledger VALUES (9, 'ro')"));
            }
            c1.setReadOnly(false);
        }
    }

    @Test
    void streamingFetchSizeEarlyCloseAndMaxRows() throws Exception {
        try (Connection conn = DriverManager.getConnection("jdbc:trixdb:mem:?dialect=mysql");
             Statement st = conn.createStatement()) {
            st.execute("CREATE TABLE nums (n BIGINT PRIMARY KEY)");
            try (PreparedStatement ins = conn.prepareStatement("INSERT INTO nums VALUES (?)")) {
                for (int i = 1; i <= 25; i++) {
                    ins.setInt(1, i);
                    ins.addBatch();
                }
                ins.executeBatch();
            }

            // Small fetchSize forces multiple native batches
            st.setFetchSize(4);
            try (ResultSet rs = st.executeQuery("SELECT n FROM nums ORDER BY n")) {
                int count = 0;
                while (rs.next()) {
                    count++;
                    assertEquals(count, rs.getInt(1));
                }
                assertEquals(25, count);
            }

            // Early close after 3 rows
            st.setFetchSize(4);
            try (ResultSet rs = st.executeQuery("SELECT n FROM nums ORDER BY n")) {
                assertTrue(rs.next());
                assertTrue(rs.next());
                assertTrue(rs.next());
            }

            // maxRows cap
            st.setMaxRows(7);
            try (ResultSet rs = st.executeQuery("SELECT n FROM nums ORDER BY n")) {
                int count = 0;
                while (rs.next()) count++;
                assertEquals(7, count);
            }
        }
    }

    @Test
    void stableExceptionMappingAndUnsupportedRejection() throws Exception {
        try (Connection conn = DriverManager.getConnection("jdbc:trixdb:mem:?dialect=mysql");
             Statement st = conn.createStatement()) {
            st.execute("CREATE TABLE ex_test (id BIGINT PRIMARY KEY, name VARCHAR(16) NOT NULL)");
            st.executeUpdate("INSERT INTO ex_test VALUES (1, 'a')");

            assertThrows(SQLIntegrityConstraintViolationException.class,
                    () -> st.executeUpdate("INSERT INTO ex_test VALUES (1, 'dup')"));
            assertThrows(SQLSyntaxErrorException.class,
                    () -> st.executeQuery("SELECT * FROM does_not_exist"));
            assertThrows(SQLSyntaxErrorException.class,
                    () -> st.execute("SELEC BROKEN SYNTAX"));
            assertThrows(SQLFeatureNotSupportedException.class,
                    () -> conn.prepareCall("{call foo()}"));
            // Late division by zero error during query evaluation
            try (Connection ora = DriverManager.getConnection("jdbc:trixdb:mem:?dialect=oracle");
                 Statement ost = ora.createStatement()) {
                assertThrows(SQLDataException.class,
                        () -> {
                            try (ResultSet rs = ost.executeQuery("SELECT 1 / 0 FROM DUAL")) {
                                rs.next();
                            }
                        });
            }
        }
    }

    @Test
    void sharedNamedMemoryAcrossDialectsAndConflictingFileOptions(@TempDir Path tempDir) throws Exception {
        // Independent anonymous memory databases must not share tables
        try (Connection a = DriverManager.getConnection("jdbc:trixdb:mem:?dialect=mysql");
             Connection b = DriverManager.getConnection("jdbc:trixdb:mem:?dialect=mysql");
             Statement sa = a.createStatement();
             Statement sb = b.createStatement()) {
            sa.execute("CREATE TABLE only_in_a (id BIGINT PRIMARY KEY)");
            assertThrows(SQLSyntaxErrorException.class, () -> sb.executeQuery("SELECT * FROM only_in_a"));
        }

        // Shared named memory database across Oracle and MySQL DataSources
        String sharedName = "shared-" + UUID.randomUUID();
        try (TrixDataSource mysqlDs = new TrixDataSource("jdbc:trixdb:mem:" + sharedName + "?dialect=mysql");
             TrixDataSource oracleDs = new TrixDataSource("jdbc:trixdb:mem:" + sharedName + "?dialect=oracle")) {
            try (Connection mc = mysqlDs.getConnection();
                 Statement ms = mc.createStatement()) {
                ms.execute("CREATE TABLE shared_tbl (id BIGINT PRIMARY KEY, label VARCHAR(32))");
                ms.executeUpdate("INSERT INTO shared_tbl VALUES (42, 'from-mysql')");
            }
            try (Connection oc = oracleDs.getConnection();
                 PreparedStatement ops = oc.prepareStatement("SELECT label FROM shared_tbl WHERE id = :1")) {
                ops.setInt(1, 42);
                try (ResultSet rs = ops.executeQuery()) {
                    assertTrue(rs.next());
                    assertEquals("from-mysql", rs.getString(1));
                }
            }
        }
        // After both DataSources and connections close, named memory DB is cleaned up
        assertFalse(TrixDatabaseRegistry.defaultRegistry().hasNamedMemory(sharedName));

        // Conflicting durability options on the same open file database must be rejected
        Path dbFile = tempDir.resolve("conflict-db");
        String fileUrlImmediate = "jdbc:trixdb:file:" + dbFile + "?dialect=mysql&durability=immediate";
        String fileUrlNone = "jdbc:trixdb:file:" + dbFile + "?dialect=mysql&durability=none";
        try (Connection c1 = DriverManager.getConnection(fileUrlImmediate)) {
            assertThrows(SQLException.class, () -> DriverManager.getConnection(fileUrlNone));
        }
    }

    @Test
    void statementCancelIsLockFreeAndSafe() throws Exception {
        try (Connection conn = DriverManager.getConnection("jdbc:trixdb:mem:?dialect=mysql");
             Statement st = conn.createStatement()) {
            // Cancel on an idle statement is a safe no-op; subsequent queries continue working
            st.cancel();
            try (ResultSet rs = st.executeQuery("SELECT 1")) {
                assertTrue(rs.next());
                assertEquals(1, rs.getInt(1));
            }
        }
    }
}

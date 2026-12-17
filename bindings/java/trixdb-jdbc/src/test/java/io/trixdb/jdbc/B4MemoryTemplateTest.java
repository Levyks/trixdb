package io.trixdb.jdbc;

import io.trixdb.nativeffi.SqlDialect;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.EnumSource;

import java.nio.file.Path;
import java.sql.Connection;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.Callable;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;

import static org.junit.jupiter.api.Assertions.*;

/**
 * B4 acceptance test suite: JVM memory template capture, committed-only cut,
 * parent/template lifetime independence, parallel fork isolation, child DDL,
 * and sequence/auto-increment independence.
 */
class B4MemoryTemplateTest {

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void committedOnlyCaptureParentDropAndParallelForkIsolation(SqlDialect dialect) throws Exception {
        String createTable = dialect == SqlDialect.ORACLE
                ? "CREATE TABLE accounts (id NUMBER PRIMARY KEY, owner VARCHAR2(64), balance NUMBER(12,2))"
                : "CREATE TABLE accounts (id BIGINT PRIMARY KEY, owner VARCHAR(64), balance DECIMAL(12,2))";

        TrixEmbeddedTemplate template;
        try (TrixEmbeddedDatabase seed = TrixEmbeddedDatabase.inMemory()) {
            TrixDataSource seedDs = seed.dataSource(dialect);
            try (Connection conn = seedDs.getConnection();
                 Statement st = conn.createStatement()) {
                st.execute(createTable);
                st.executeUpdate("INSERT INTO accounts VALUES (1, 'seed-alice', 100.00)");
                st.executeUpdate("INSERT INTO accounts VALUES (2, 'seed-bob', 200.00)");
            }

            // Start an uncommitted transaction on seed; it MUST NOT appear in the captured template
            try (Connection uncommitted = seedDs.getConnection()) {
                uncommitted.setAutoCommit(false);
                try (Statement st = uncommitted.createStatement()) {
                    st.executeUpdate("INSERT INTO accounts VALUES (999, 'uncommitted-ghost', 9999.00)");
                }
                template = seed.template();
                uncommitted.rollback();
            }
        }
        // Seed database is now CLOSED; template must remain fully usable!

        try (template) {
            int workers = 16;
            ExecutorService pool = Executors.newFixedThreadPool(8);
            try {
                List<Callable<Integer>> tasks = new ArrayList<>();
                for (int i = 0; i < workers; i++) {
                    final int workerId = i;
                    tasks.add(() -> {
                        try (TrixEmbeddedDatabase child = template.fork()) {
                            TrixDataSource ds = child.dataSource(dialect);
                            try (Connection c = ds.getConnection();
                                 Statement st = c.createStatement()) {
                                // Verify committed seed rows present and uncommitted ghost absent
                                try (ResultSet rs = st.executeQuery("SELECT COUNT(*) FROM accounts")) {
                                    assertTrue(rs.next());
                                    assertEquals(2, rs.getInt(1));
                                }

                                // Perform child-specific DML AND child-specific DDL
                                st.executeUpdate("INSERT INTO accounts VALUES (" + (100 + workerId) + ", 'worker-" + workerId + "', 50.00)");
                                st.executeUpdate("UPDATE accounts SET balance = balance + " + workerId + " WHERE id = 1");
                                st.execute("CREATE TABLE child_extra_" + workerId + " (k INT PRIMARY KEY)");
                                st.executeUpdate("INSERT INTO child_extra_" + workerId + " VALUES (" + workerId + ")");

                                try (ResultSet rs = st.executeQuery("SELECT COUNT(*) FROM accounts")) {
                                    assertTrue(rs.next());
                                    assertEquals(3, rs.getInt(1));
                                }
                            }
                            assertEquals(0L, child.activeSessions());
                            return workerId;
                        }
                    });
                }

                List<Future<Integer>> futures = pool.invokeAll(tasks);
                for (int i = 0; i < workers; i++) {
                    assertEquals(i, futures.get(i).get());
                }
            } finally {
                pool.shutdownNow();
            }

            // Fork one more child and verify zero leakage from any sibling
            try (TrixEmbeddedDatabase cleanChild = template.fork()) {
                TrixDataSource ds = cleanChild.dataSource(dialect);
                try (Connection c = ds.getConnection();
                     Statement st = c.createStatement()) {
                    try (ResultSet rs = st.executeQuery("SELECT COUNT(*), SUM(balance) FROM accounts")) {
                        assertTrue(rs.next());
                        assertEquals(2, rs.getInt(1));
                        assertEquals(300.0, rs.getDouble(2), 0.001);
                    }
                    assertThrows(SQLException.class, () -> st.executeQuery("SELECT * FROM child_extra_0"));
                }
            }
        }
        // Closed template must reject further forks
        assertThrows(SQLException.class, template::fork);
    }

    @Test
    void sequenceIndependenceAcrossForkedChildrenOracle() throws Exception {
        TrixEmbeddedTemplate template;
        try (TrixEmbeddedDatabase seed = TrixEmbeddedDatabase.inMemory()) {
            TrixDataSource ds = seed.dataSource(SqlDialect.ORACLE);
            try (Connection c = ds.getConnection();
                 Statement st = c.createStatement()) {
                st.execute("CREATE SEQUENCE order_seq START WITH 100 INCREMENT BY 1");
                st.execute("CREATE TABLE orders (id NUMBER PRIMARY KEY, tag VARCHAR2(32))");
                st.executeUpdate("INSERT INTO orders VALUES (order_seq.NEXTVAL, 'seed')");
            }
            template = seed.template();
        }

        // Child survives even after template closes
        TrixEmbeddedDatabase childA = template.fork();
        TrixEmbeddedDatabase childB = template.fork();
        template.close();

        try (childA; childB) {
            long nextA1 = nextSeqVal(childA, "A-1");
            long nextA2 = nextSeqVal(childA, "A-2");
            long nextB1 = nextSeqVal(childB, "B-1");
            assertEquals(101L, nextA1);
            assertEquals(102L, nextA2);
            // Child B's sequence must be completely independent of Child A's advances!
            assertEquals(101L, nextB1);
        }
    }

    private static long nextSeqVal(TrixEmbeddedDatabase db, String tag) throws Exception {
        try (Connection c = db.dataSource(SqlDialect.ORACLE).getConnection();
             PreparedStatement ps = c.prepareStatement("INSERT INTO orders VALUES (order_seq.NEXTVAL, :1)");
             Statement st = c.createStatement()) {
            ps.setString(1, tag);
            ps.executeUpdate();
            try (ResultSet rs = st.executeQuery("SELECT MAX(id) FROM orders")) {
                assertTrue(rs.next());
                return rs.getLong(1);
            }
        }
    }

    @Test
    void fileBackedDatabaseRejectsMemoryTemplateCapture(@TempDir Path tempDir) throws Exception {
        try (TrixEmbeddedDatabase fileDb = TrixEmbeddedDatabase.open(tempDir.resolve("persistent"))) {
            assertThrows(SQLFeatureNotSupportedException.class, fileDb::template);
        }
    }
}

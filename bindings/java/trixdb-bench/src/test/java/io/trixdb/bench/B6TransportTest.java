package io.trixdb.bench;

import io.trixdb.jdbc.TrixConnection;
import io.trixdb.jdbc.TrixDatabaseRegistry;
import io.trixdb.jdbc.TrixEmbeddedDatabase;
import io.trixdb.jdbc.TrixTransportMetrics;
import io.trixdb.nativeffi.SqlDialect;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.Statement;
import java.util.UUID;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

class B6TransportTest {
    @AfterEach
    void cleanup() {
        TrixTransportMetrics.disable();
        TrixDatabaseRegistry.defaultRegistry().closeAll();
    }

    private static String url() {
        return "jdbc:trixdb:mem:b6-" + UUID.randomUUID() + "?dialect=mysql&keepAlive=true";
    }

    @Test
    void boundedFetchesAndNoPerCellJniCalls() throws Exception {
        try (Connection connection = DriverManager.getConnection(url())) {
            try (Statement statement = connection.createStatement()) {
                statement.execute("CREATE TABLE items(id BIGINT PRIMARY KEY, label VARCHAR(64))");
            }
            int total = 10_000;
            try (PreparedStatement seed = connection.prepareStatement("INSERT INTO items VALUES (?, ?)")) {
                for (int i = 1; i <= total; i++) {
                    seed.setLong(1, i);
                    seed.setString(2, "item-" + i);
                    seed.addBatch();
                }
                seed.executeBatch();
            }
            TrixTransportMetrics.enable();
            try (PreparedStatement query = connection.prepareStatement(
                    "SELECT id, label FROM items ORDER BY id")) {
                query.setFetchSize(512);
                TrixTransportMetrics.reset();
                int rows = 0;
                try (ResultSet rs = query.executeQuery()) {
                    // One initial fetch occurs on the first next(); afterwards getters must be local.
                    assertTrue(rs.next());
                    rows++;
                    TrixTransportMetrics.Snapshot beforeGetters = TrixTransportMetrics.snapshot();
                    long sum = 0;
                    for (int i = 0; i < 2_000; i++) {
                        sum += rs.getLong(1);
                        sum += rs.getString(2).length();
                        rs.wasNull();
                    }
                    TrixTransportMetrics.Snapshot afterGetters = TrixTransportMetrics.snapshot();
                    assertTrue(sum > 0);
                    assertEquals(beforeGetters, afterGetters,
                            "scalar getters must not cross JNI");
                    while (rs.next()) {
                        rows++;
                    }
                }
                TrixTransportMetrics.Snapshot snapshot = TrixTransportMetrics.snapshot();
                assertEquals(total, rows);
                assertEquals(total, snapshot.fetchedRows());
                assertEquals(20, snapshot.fetchCalls());
                assertTrue(snapshot.fetchedEngineBytes() > 0);
                // per query: token create/close (2), query (1), columns (1),
                // cursor close/close_checked (2), plus fetches
                assertEquals(6 + 20, snapshot.nativeCalls());
            }
        }
    }

    @Test
    void parameterSettersAndAddBatchStayLocal() throws Exception {
        try (Connection connection = DriverManager.getConnection(url())) {
            try (Statement statement = connection.createStatement()) {
                statement.execute("CREATE TABLE local_batch(id BIGINT PRIMARY KEY, label VARCHAR(16))");
            }
            try (PreparedStatement insert = connection.prepareStatement(
                    "INSERT INTO local_batch VALUES (?, ?)")) {
                TrixTransportMetrics.enable();
                TrixTransportMetrics.reset();
                for (int i = 0; i < 100; i++) {
                    insert.setLong(1, i);
                    insert.setString(2, "v" + i);
                    insert.addBatch();
                }
                TrixTransportMetrics.Snapshot beforeExecute = TrixTransportMetrics.snapshot();
                assertEquals(0, beforeExecute.nativeCalls());

                TrixTransportMetrics.reset();
                assertEquals(100, insert.executeBatch().length);
                TrixTransportMetrics.Snapshot afterExecute = TrixTransportMetrics.snapshot();
                assertEquals(1, afterExecute.executeCalls());
                assertEquals(3, afterExecute.nativeCalls(),
                        "batch must be one execution crossing plus cancellation token bookkeeping");
                assertEquals(0, afterExecute.fetchCalls());
            }
        }
    }

    @Test
    void earlyCloseReleasesCursorAndKeepsConnectionUsable() throws Exception {
        try (Connection connection = DriverManager.getConnection(url())) {
            try (Statement statement = connection.createStatement()) {
                statement.execute("CREATE TABLE early_close(id BIGINT PRIMARY KEY, label VARCHAR(32))");
                for (int i = 1; i <= 600; i++) {
                    statement.executeUpdate("INSERT INTO early_close VALUES (" + i + ", 'row-" + i + "')");
                }
            }
            TrixTransportMetrics.enable();
            try (PreparedStatement query = connection.prepareStatement(
                    "SELECT id, label FROM early_close ORDER BY id")) {
                query.setFetchSize(512);
                TrixTransportMetrics.reset();
                try (ResultSet rs = query.executeQuery()) {
                    assertTrue(rs.next());
                    assertEquals(1L, rs.getLong(1));
                }
                TrixTransportMetrics.Snapshot snapshot = TrixTransportMetrics.snapshot();
                assertEquals(1, snapshot.fetchCalls());
                assertEquals(512, snapshot.fetchedRows());
                assertEquals(2, snapshot.closeCalls());
                // token/query/columns/close/token + one fetch
                assertEquals(6 + 1, snapshot.nativeCalls());
            }
            try (Statement statement = connection.createStatement();
                 ResultSet rs = statement.executeQuery("SELECT COUNT(*) FROM early_close")) {
                assertTrue(rs.next());
                assertEquals(600L, rs.getLong(1));
            }
        }
    }

    @Test
    void embeddedDatabaseConnectionResourceSettles() throws Exception {
        try (TrixEmbeddedDatabase db = TrixEmbeddedDatabase.inMemory();
             Connection connection = db.dataSource(SqlDialect.MY_SQL).getConnection();
             Statement statement = connection.createStatement()) {
            statement.execute("CREATE TABLE churn(id BIGINT PRIMARY KEY)");
            assertEquals(1, db.activeSessions());
        }
    }
}

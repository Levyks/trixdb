package io.trixdb.micronaut;

import io.micronaut.context.ApplicationContext;
import io.trixdb.jdbc.TrixEmbeddedDatabase;
import io.trixdb.nativeffi.SqlDialect;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.util.HashMap;
import java.util.Map;
import java.util.UUID;
import javax.sql.DataSource;
import org.junit.jupiter.api.Test;
import static org.junit.jupiter.api.Assertions.*;

class TrixMicronautTest {
    private Map<String, Object> config() {
        return new HashMap<>(Map.of(
                "datasources.default.url", "jdbc:trixdb:mem:" + UUID.randomUUID() + "?dialect=mysql",
                "datasources.default.driver-class-name", "io.trixdb.jdbc.TrixDriver",
                "datasources.default.maximum-pool-size", 3,
                "flyway.datasources.default.enabled", true,
                "trixdb.listeners.mysql.enabled", true,
                "trixdb.listeners.oracle.enabled", true));
    }

    @Test void sharesMigrationsAndStopsListeners() throws Exception {
        InetSocketAddress mysql;
        InetSocketAddress oracle;
        try (var context = ApplicationContext.run(config())) {
            var listeners = context.getBean(TrixListeners.class);
            mysql = listeners.mysql().orElseThrow().localAddress();
            oracle = listeners.oracle().orElseThrow().localAddress();
            connect(mysql);
            connect(oracle);
            var db = context.getBean(TrixEmbeddedDatabase.class);
            try (var pool = context.getBean(DataSource.class).getConnection();
                 var insert = pool.createStatement();
                 var ds = db.dataSource(SqlDialect.MY_SQL);
                 var c = ds.getConnection(); var s = c.createStatement()) {
                insert.execute("INSERT INTO sensor VALUES (23)");
                try (var rows = s.executeQuery("SELECT id FROM sensor ORDER BY id")) {
                    assertTrue(rows.next());
                    assertEquals(17, rows.getInt(1));
                    assertTrue(rows.next());
                    assertEquals(23, rows.getInt(1));
                }
            }
        }
        assertThrows(IOException.class, () -> connect(mysql));
        assertThrows(IOException.class, () -> connect(oracle));
    }

    private void connect(InetSocketAddress address) throws IOException {
        try (var socket = new Socket()) { socket.connect(address, 2000); }
    }

    @Test void migrationFailurePrecedesBinding() {
        var config = config();
        config.put("flyway.datasources.default.locations", "classpath:broken");
        // An invalid port would fail before the migration if binding ran first.
        config.put("trixdb.listeners.mysql.port", 65536);
        try (var context = ApplicationContext.builder().properties(config).build()) {
            var failure = assertThrows(RuntimeException.class, context::start);
            assertTrue(failure.toString().contains("V1__fail.sql"), failure::toString);
        }
    }
}

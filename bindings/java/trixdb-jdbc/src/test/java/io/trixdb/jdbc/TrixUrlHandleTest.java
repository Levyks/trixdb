package io.trixdb.jdbc;

import io.trixdb.nativeffi.SqlDialect;
import java.nio.file.Path;
import java.sql.DriverManager;
import java.sql.SQLException;
import java.util.UUID;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;
import static org.junit.jupiter.api.Assertions.*;

class TrixUrlHandleTest {
    @Test void sharedLifetime(@TempDir Path tmp) throws Exception {
        check("jdbc:trixdb:mem:" + UUID.randomUUID() + "?dialect=mysql");
        check("jdbc:trixdb:file:" + tmp.resolve("db.redb") + "?dialect=mysql");
    }

    @Test void pageCacheIsAnOptionOfTheUrl(@TempDir Path tmp) throws Exception {
        String url = "jdbc:trixdb:file:" + tmp.resolve("cache.redb") + "?dialect=mysql";
        assertTrue(TrixJdbcUrl.parse(url, null).openOptions().pageCacheBytes().isEmpty());
        assertThrows(SQLException.class, () -> TrixJdbcUrl.parse(url + "&pageCacheBytes=0", null));
        assertThrows(SQLException.class, () -> TrixJdbcUrl.parse(url + "&pageCacheBytes=big", null));
        try (var db = TrixEmbeddedDatabase.open(url + "&pageCacheBytes=1048576");
             var peer = DriverManager.getConnection(url + "&pageCacheBytes=1048576");
             var s = peer.createStatement()) {
            s.execute("CREATE TABLE cached (id INTEGER PRIMARY KEY)");
            assertThrows(SQLException.class, () -> DriverManager.getConnection(url));
        }
        check(url + "&pageCacheBytes=1048576");
    }

    private void check(String url) throws Exception {
        try (var db = TrixEmbeddedDatabase.open(url);
             var ds = db.dataSource(SqlDialect.MY_SQL);
             var c = ds.getConnection()) {
            try (var peer = DriverManager.getConnection(url); var s = peer.createStatement()) {
                s.execute("CREATE TABLE shared_rows (id INTEGER PRIMARY KEY)");
                s.execute("INSERT INTO shared_rows VALUES (3)");
            }
            db.close();
            assertThrows(SQLException.class, () -> ds.getConnection());
            try (var s = c.createStatement(); var rows = s.executeQuery("SELECT id FROM shared_rows")) {
                assertTrue(rows.next());
                assertEquals(3, rows.getInt(1));
            }
        }
    }
}

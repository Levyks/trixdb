package io.trixdb.bench;

import io.trixdb.jdbc.TrixDatabaseRegistry;
import io.trixdb.jdbc.TrixEmbeddedDatabase;
import io.trixdb.nativeffi.SqlDialect;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

import java.net.URL;
import java.net.URLClassLoader;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.Driver;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.Statement;
import java.util.Properties;
import java.util.ServiceLoader;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

class B8QualificationTest {
    @AfterEach
    void cleanup() {
        TrixDatabaseRegistry.defaultRegistry().closeAll();
    }

    @Test
    void packagedClassesReloadCleanlyAndReopenFileDatabase() throws Exception {
        Path classesRoot = Path.of("..").toAbsolutePath().normalize();
        URL nativeClasses = classesRoot.resolve("trixdb-native/target/classes").toUri().toURL();
        URL jdbcClasses = classesRoot.resolve("trixdb-jdbc/target/classes").toUri().toURL();
        Path dataDir = Files.createTempDirectory("trixdb-file-reload-");
        Path store = dataDir.resolve("orders");
        String url = "jdbc:trixdb:file:" + store.toAbsolutePath() + "?dialect=mysql";

        try {
            try (URLClassLoader loader = new URLClassLoader(
                    new URL[] {nativeClasses, jdbcClasses}, ClassLoader.getPlatformClassLoader());
                 Connection connection = openFirstDriver(loader, url)) {
                assertNotNull(connection);
                try (Statement statement = connection.createStatement()) {
                    statement.execute("CREATE TABLE reload_items(id BIGINT PRIMARY KEY, label VARCHAR(32))");
                    statement.executeUpdate("INSERT INTO reload_items VALUES (1, 'persisted')");
                }
            }
            try (URLClassLoader loader = new URLClassLoader(
                    new URL[] {nativeClasses, jdbcClasses}, ClassLoader.getPlatformClassLoader());
                 Connection connection = openFirstDriver(loader, url)) {
                try (PreparedStatement query = connection.prepareStatement(
                        "SELECT label FROM reload_items WHERE id = ?")) {
                    query.setLong(1, 1);
                    try (ResultSet rs = query.executeQuery()) {
                        assertTrue(rs.next());
                        assertEquals("persisted", rs.getString(1));
                    }
                }
            }
        } finally {
            deleteTree(dataDir);
        }
    }

    private static Connection openFirstDriver(ClassLoader loader, String url) throws Exception {
        Driver driver = ServiceLoader.load(Driver.class, loader).iterator().next();
        return driver.connect(url, new Properties());
    }

    private static void deleteTree(Path path) throws Exception {
        if (!Files.exists(path)) {
            return;
        }
        try (var walk = Files.walk(path)) {
            walk.sorted(java.util.Comparator.reverseOrder()).forEach(p -> {
                try {
                    Files.deleteIfExists(p);
                } catch (Exception ignored) {
                    // Best-effort cleanup of a temporary file store.
                }
            });
        }
    }

    @Test
    void connectionChurnReleasesSessionsAndExplicitCloseWorks() throws Exception {
        try (TrixEmbeddedDatabase db = TrixEmbeddedDatabase.inMemory()) {
            for (int i = 0; i < 100; i++) {
                try (Connection connection = db.dataSource(SqlDialect.MY_SQL).getConnection()) {
                    try (Statement statement = connection.createStatement()) {
                        // Leave the result set to be closed by statement/connection cleanup.
                        statement.executeQuery("SELECT 1");
                    }
                }
                assertEquals(0L, db.activeSessions());
            }
            try (Connection connection = db.dataSource(SqlDialect.MY_SQL).getConnection()) {
                assertEquals(1L, db.activeSessions());
            }
            assertEquals(0L, db.activeSessions());
        }
    }
}

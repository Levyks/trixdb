package io.trixdb.flyway;

import io.trixdb.jdbc.TrixEmbeddedDatabase;
import java.sql.DriverManager;
import java.util.UUID;
import org.flywaydb.core.Flyway;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;
import static org.junit.jupiter.api.Assertions.*;

class TrixMigrationTest {
    @ParameterizedTest
    @ValueSource(strings = {"mysql", "oracle"})
    void migrateAndValidate(String dialect) throws Exception {
        String url = "jdbc:trixdb:mem:" + UUID.randomUUID() + "?dialect=" + dialect;
        try (var db = TrixEmbeddedDatabase.open(url)) {
            var flyway = Flyway.configure().dataSource(url, null, null)
                    .locations("classpath:upgrade").load();
            assertEquals(2, flyway.migrate().migrationsExecuted);
            flyway.validate();
            assertEquals(0, flyway.migrate().migrationsExecuted);
            try (var c = DriverManager.getConnection(url);
                 var s = c.createStatement(); var rs = s.executeQuery("SELECT id FROM migrated")) {
                assertTrue(rs.next());
                assertEquals(42, rs.getInt(1));
            }
        }
    }
}

package io.trixdb.migrations.example;

import io.trixdb.migrations.FormatDependency;
import io.trixdb.migrations.LoadedMigrationResources;
import io.trixdb.migrations.MigrationResourceLoader;
import io.trixdb.migrations.PackagedMigration;
import org.junit.jupiter.api.Test;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

class MavenPackagedResourcesTest {
    @Test
    void mavenGenerateResourcesPackagesLoadableClasspathResources() throws Exception {
        LoadedMigrationResources loaded = MigrationResourceLoader.load(getClass().getClassLoader());

        assertEquals("mysql", loaded.dialect());
        assertEquals(List.of("app.name", "schema"), List.copyOf(loaded.config().keySet()));
        assertEquals("orders", loaded.config().get("app.name"));
        assertEquals("orders_maven", loaded.config().get("schema"));
        assertEquals(List.of(new FormatDependency("trixdb.manifest", "1")), loaded.formatDependencies());
        assertEquals(
                List.of("migrations/V001__create_orders.sql", "migrations/V002__add_orders_index.sql"),
                loaded.migrations().stream().map(PackagedMigration::path).toList());
        assertEquals(List.of("seeds/orders_seed.sql"),
                loaded.seeds().stream().map(PackagedMigration::path).toList());
        assertTrue(loaded.fingerprint().matches("[0-9a-f]{64}"));

        Path migrationsSource = Path.of("src/main/migrations");
        Path seedsSource = Path.of("src/main/seeds");
        String v1 = new String(loaded.migrations().get(0).readAllBytes(1024 * 1024), StandardCharsets.UTF_8);
        String v2 = new String(loaded.migrations().get(1).readAllBytes(1024 * 1024), StandardCharsets.UTF_8);
        String seed = new String(loaded.seeds().get(0).readAllBytes(1024 * 1024), StandardCharsets.UTF_8);
        assertEquals(Files.readString(migrationsSource.resolve("V001__create_orders.sql")), v1);
        assertEquals(Files.readString(migrationsSource.resolve("V002__add_orders_index.sql")), v2);
        assertEquals(Files.readString(seedsSource.resolve("orders_seed.sql")), seed);
        assertNotNull(getClass().getClassLoader().getResource("trixdb/migrations/manifest.json"));
    }
}

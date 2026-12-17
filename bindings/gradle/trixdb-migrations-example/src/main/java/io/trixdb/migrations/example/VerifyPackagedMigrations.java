package io.trixdb.migrations.example;

import io.trixdb.migrations.FormatDependency;
import io.trixdb.migrations.LoadedMigrationResources;
import io.trixdb.migrations.MigrationResourceLoader;
import io.trixdb.migrations.PackagedMigration;

import java.nio.charset.StandardCharsets;
import java.util.List;

/** Verifies that Gradle packaged migration resources load from the built JAR. */
public final class VerifyPackagedMigrations {
    private VerifyPackagedMigrations() {
    }

    public static void main(String[] args) throws Exception {
        LoadedMigrationResources loaded =
                MigrationResourceLoader.load(VerifyPackagedMigrations.class.getClassLoader());

        require("oracle".equals(loaded.dialect()), "dialect should be oracle: " + loaded.dialect());
        require("orders".equals(loaded.config().get("app.name")), "config app.name mismatch");
        require("orders_gradle".equals(loaded.config().get("schema")), "config schema mismatch");
        require(List.of("app.name", "schema").equals(List.copyOf(loaded.config().keySet())),
                "config key order mismatch: " + loaded.config().keySet());
        require(List.of(new FormatDependency("trixdb.manifest", "1")).equals(loaded.formatDependencies()),
                "format dependency mismatch");
        List<String> migrations = loaded.migrations().stream().map(PackagedMigration::path).toList();
        require(List.of(
                        "migrations/V001__create_orders.sql",
                        "migrations/V002__add_orders_index.sql").equals(migrations),
                "migration order mismatch: " + migrations);
        require(List.of("seeds/orders_seed.sql").equals(
                        loaded.seeds().stream().map(PackagedMigration::path).toList()),
                "seed path mismatch");
        require(loaded.fingerprint().matches("[0-9a-f]{64}"), "fingerprint must be SHA-256 hex");
        String v1 = new String(loaded.migrations().get(0).readAllBytes(1024 * 1024), StandardCharsets.UTF_8);
        require(v1.contains("CREATE TABLE orders"), "migration content mismatch");
        String seed = new String(loaded.seeds().get(0).readAllBytes(1024 * 1024), StandardCharsets.UTF_8);
        require(seed.contains("gradle-alice"), "seed content mismatch");
        require(VerifyPackagedMigrations.class.getClassLoader()
                        .getResource("trixdb/migrations/manifest.json") != null,
                "manifest resource missing from JAR");

        System.out.println("Gradle packaged migration resources verified: " + loaded.fingerprint());
    }

    private static void require(boolean condition, String message) {
        if (!condition) {
            throw new AssertionError(message);
        }
    }
}

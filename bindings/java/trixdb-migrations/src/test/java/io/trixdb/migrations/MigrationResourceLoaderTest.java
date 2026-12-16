package io.trixdb.migrations;

import org.junit.jupiter.api.Test;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

class MigrationResourceLoaderTest {
    private static final String FIXTURE_ROOT = "io/trixdb/migrations/fixture";
    private static final String MIGRATION_ONE = "migrations/V001__create_orders.sql";
    private static final String MIGRATION_TWO = "migrations/V002__add_orders_index.sql";
    private static final String SEED = "seeds/orders_seed.sql";

    private static final String V1_CONTENT =
            "CREATE TABLE orders (id BIGINT PRIMARY KEY, customer VARCHAR(64) NOT NULL, total DECIMAL(12,2) NOT NULL);\n";
    private static final String V2_CONTENT =
            "CREATE INDEX orders_customer_idx ON orders (customer);\n";
    private static final String SEED_CONTENT =
            "INSERT INTO orders (id, customer, total) VALUES (1, 'fixture-alice', 100.00);\n"
                    + "INSERT INTO orders (id, customer, total) VALUES (2, 'fixture-bob', 200.00);\n";

    @Test
    void loadsValidFixtureMetadataDigestsAndOrderedResources() throws Exception {
        LoadedMigrationResources loaded =
                MigrationResourceLoader.load(getClass().getClassLoader(), FIXTURE_ROOT);

        assertEquals(MigrationResourceLoader.MANIFEST_SCHEMA, loaded.schema());
        assertEquals(1, loaded.schemaVersion());
        assertEquals("mysql", loaded.dialect());
        assertEquals(List.of("app.name", "schema"), List.copyOf(loaded.config().keySet()));
        assertEquals(Map.of("app.name", "orders", "schema", "orders_fixture"), loaded.config());
        assertEquals(List.of(new FormatDependency("trixdb.manifest", "1")), loaded.formatDependencies());

        assertEquals(List.of(MIGRATION_ONE, MIGRATION_TWO), paths(loaded.migrations()));
        assertEquals(List.of(SEED), paths(loaded.seeds()));
        assertEquals(List.of(MIGRATION_ONE, MIGRATION_TWO, SEED), paths(loaded.allResources()));

        assertEquals(106, loaded.migrations().get(0).size());
        assertEquals("43a379a3b66d303e84515c3b70303d81674ca6a85f3fb4b91a00872f8620dc74",
                loaded.migrations().get(0).sha256());
        assertEquals(55, loaded.migrations().get(1).size());
        assertEquals("f1c72d850ee35bfc62cd7a20d3e199cb49c38ef4ccc1ede7a28c0e2ac78710ba",
                loaded.migrations().get(1).sha256());
        assertEquals(154, loaded.seeds().get(0).size());
        assertEquals("2e57b8f117009ddd769935a1f8952968ec6262c5fa7531caf5684015f92cd5fe",
                loaded.seeds().get(0).sha256());

        assertEquals("4d1b6daefac24711c18d6e50fa44efd4683ce68d09843275057717053b4195ad", loaded.dialectDigest());
        assertEquals("33a1ea51373287ed374d865a67902988699a5e7589afb0d1a067205f9c0a43cd", loaded.configDigest());
        assertEquals("4b1a1e275eea87a1c45f28f7b8d2cf6dbe2d0a7d4ef01819f00ca9432c1b89bf",
                loaded.formatDependenciesDigest());
        assertEquals("806bff246d739a139d477c84b05726208743ec30aff0eb5eab197606aa4fa4d2", loaded.migrationsDigest());
        assertEquals("b24842ccaba0a0fa2b71c6cf93e4c790ba938b9196532c267d38d010811135ca", loaded.seedsDigest());
        assertEquals("6c2b56af84ed50a7adbbaaa347cc9cccd6ae13184e80ed00cef68d163ebe4c49", loaded.fingerprint());

        PackagedMigration migrationOne = loaded.migrations().get(0);
        assertEquals(FIXTURE_ROOT + "/" + MIGRATION_ONE, migrationOne.resourceName());
        assertArrayEquals(V1_CONTENT.getBytes(StandardCharsets.UTF_8), migrationOne.readAllBytes(106));
        assertArrayEquals(V2_CONTENT.getBytes(StandardCharsets.UTF_8), loaded.migrations().get(1).readAllBytes(1_000));
        assertArrayEquals(SEED_CONTENT.getBytes(StandardCharsets.UTF_8), loaded.seeds().get(0).readAllBytes(1_000));

        ByteArrayOutputStream copied = new ByteArrayOutputStream();
        migrationOne.copyTo(copied, 106);
        assertArrayEquals(V1_CONTENT.getBytes(StandardCharsets.UTF_8), copied.toByteArray());

        try (InputStream stream = migrationOne.openStream()) {
            assertNotNull(stream);
            assertArrayEquals(V1_CONTENT.getBytes(StandardCharsets.UTF_8), stream.readAllBytes());
        }
    }

    @Test
    void rejectsMissingTamperedCorruptAndTamperedManifestInputs() throws Exception {
        Map<String, byte[]> valid = fixtureMap();

        Map<String, byte[]> missingManifest = copyMap(valid);
        missingManifest.remove(FIXTURE_ROOT + "/manifest.json");
        MigrationResourceException missingManifestError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(missingManifest), FIXTURE_ROOT));
        assertTrue(missingManifestError.getMessage().contains("missing packaged manifest"),
                missingManifestError.getMessage());

        Map<String, byte[]> tamperedMigration = copyMap(valid);
        byte[] migrationBytes = V1_CONTENT.getBytes(StandardCharsets.UTF_8).clone();
        migrationBytes[0] = 'X'; // same size, different SHA-256
        tamperedMigration.put(FIXTURE_ROOT + "/" + MIGRATION_ONE, migrationBytes);
        MigrationResourceException tamperError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(tamperedMigration), FIXTURE_ROOT));
        assertTrue(tamperError.getMessage().contains("tampered packaged resource " + MIGRATION_ONE),
                tamperError.getMessage());

        Map<String, byte[]> truncatedSeed = copyMap(valid);
        truncatedSeed.put(FIXTURE_ROOT + "/" + SEED,
                "INSERT INTO orders (id) VALUES (1);\n".getBytes(StandardCharsets.UTF_8));
        MigrationResourceException truncateError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(truncatedSeed), FIXTURE_ROOT));
        assertTrue(truncateError.getMessage().contains("tampered packaged resource " + SEED),
                truncateError.getMessage());

        Map<String, byte[]> extendedSeed = copyMap(valid);
        byte[] extended = Arrays.copyOf(valid.get(FIXTURE_ROOT + "/" + SEED),
                valid.get(FIXTURE_ROOT + "/" + SEED).length + 1);
        extended[extended.length - 1] = 'X';
        extendedSeed.put(FIXTURE_ROOT + "/" + SEED, extended);
        MigrationResourceException extendedError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(extendedSeed), FIXTURE_ROOT));
        assertTrue(extendedError.getMessage().contains("tampered packaged resource " + SEED),
                extendedError.getMessage());

        Map<String, byte[]> missingMigration = copyMap(valid);
        missingMigration.remove(FIXTURE_ROOT + "/" + MIGRATION_TWO);
        MigrationResourceException missingResourceError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(missingMigration), FIXTURE_ROOT));
        assertTrue(missingResourceError.getMessage().contains("missing packaged resource: " + MIGRATION_TWO),
                missingResourceError.getMessage());

        Map<String, byte[]> malformedJson = copyMap(valid);
        malformedJson.put(FIXTURE_ROOT + "/manifest.json", "{".getBytes(StandardCharsets.UTF_8));
        MigrationResourceException malformedError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(malformedJson), FIXTURE_ROOT));
        assertTrue(malformedError.getMessage().contains("malformed manifest JSON"),
                malformedError.getMessage());

        String manifestText = new String(valid.get(FIXTURE_ROOT + "/manifest.json"), StandardCharsets.UTF_8);
        Map<String, byte[]> duplicateKey = copyMap(valid);
        duplicateKey.put(FIXTURE_ROOT + "/manifest.json",
                manifestText.replace("\"schema\": \"trixdb-migrations-manifest\",",
                        "\"schema\": \"trixdb-migrations-manifest\", \"schema\": \"trixdb-migrations-manifest\",").getBytes(StandardCharsets.UTF_8));
        MigrationResourceException duplicateError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(duplicateKey), FIXTURE_ROOT));
        assertTrue(duplicateError.getMessage().contains("duplicate object key"),
                duplicateError.getMessage());

        Map<String, byte[]> unknownKey = copyMap(valid);
        unknownKey.put(FIXTURE_ROOT + "/manifest.json",
                manifestText.replace("\"schema\": \"trixdb-migrations-manifest\",",
                        "\"schema\": \"trixdb-migrations-manifest\", \"extra\": 1,").getBytes(StandardCharsets.UTF_8));
        MigrationResourceException unknownError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(unknownKey), FIXTURE_ROOT));
        assertTrue(unknownError.getMessage().contains("unknown keys"),
                unknownError.getMessage());

        // Metadata tampering is caught by recomputed component digests.
        Map<String, byte[]> dialectTamper = copyMap(valid);
        dialectTamper.put(FIXTURE_ROOT + "/manifest.json",
                manifestText.replace("\"dialect\": \"mysql\"", "\"dialect\": \"oracle\"")
                        .getBytes(StandardCharsets.UTF_8));
        MigrationResourceException dialectError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(dialectTamper), FIXTURE_ROOT));
        assertTrue(dialectError.getMessage().contains("manifest dialect digest"),
                dialectError.getMessage());

        String fingerprint = "6c2b56af84ed50a7adbbaaa347cc9cccd6ae13184e80ed00cef68d163ebe4c49";
        Map<String, byte[]> fingerprintTamper = copyMap(valid);
        fingerprintTamper.put(FIXTURE_ROOT + "/manifest.json",
                manifestText.replace(fingerprint, "0" + fingerprint.substring(1))
                        .getBytes(StandardCharsets.UTF_8));
        MigrationResourceException fingerprintError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(fingerprintTamper), FIXTURE_ROOT));
        assertTrue(fingerprintError.getMessage().contains("manifest fingerprint digest"),
                fingerprintError.getMessage());

        Map<String, byte[]> sizeTamper = copyMap(valid);
        sizeTamper.put(FIXTURE_ROOT + "/manifest.json",
                manifestText.replace("\"size\": 106,", "\"size\": 105,")
                        .getBytes(StandardCharsets.UTF_8));
        MigrationResourceException sizeError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(sizeTamper), FIXTURE_ROOT));
        assertTrue(sizeError.getMessage().contains("manifest migrations digest"),
                sizeError.getMessage());

        Map<String, byte[]> pathEscape = copyMap(valid);
        pathEscape.put(FIXTURE_ROOT + "/manifest.json",
                manifestText.replace("migrations/V001__create_orders.sql", "migrations/../escape.sql")
                        .getBytes(StandardCharsets.UTF_8));
        MigrationResourceException pathError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(pathEscape), FIXTURE_ROOT));
        assertTrue(pathError.getMessage().contains("traversal component"),
                pathError.getMessage());
    }

    @Test
    void enforcesBoundsForManifestFilesAndReads() throws Exception {
        Map<String, byte[]> valid = fixtureMap();
        MapClassLoader loader = new MapClassLoader(valid);

        MigrationResourceException manifestLimit = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(
                        loader, FIXTURE_ROOT, new MigrationLimits(10, 1_000, 1_000, 10)));
        assertTrue(manifestLimit.getMessage().contains("exceeds the 10-byte limit"),
                manifestLimit.getMessage());

        MigrationResourceException fileCountLimit = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(
                        loader, FIXTURE_ROOT, new MigrationLimits(1_000_000, 1_000, 1_000, 2)));
        assertTrue(fileCountLimit.getMessage().contains("resource count 3 exceeds limit 2"),
                fileCountLimit.getMessage());

        MigrationResourceException perResourceLimit = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(
                        loader, FIXTURE_ROOT, new MigrationLimits(1_000_000, 100, 1_000, 10)));
        assertTrue(perResourceLimit.getMessage().contains("exceeds per-resource limit 100"),
                perResourceLimit.getMessage());

        MigrationResourceException totalLimit = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(
                        loader, FIXTURE_ROOT, new MigrationLimits(1_000_000, 1_000, 200, 10)));
        assertTrue(totalLimit.getMessage().contains("total packaged resource size exceeds limit 200"),
                totalLimit.getMessage());

        LoadedMigrationResources loaded = MigrationResourceLoader.load(loader, FIXTURE_ROOT);
        PackagedMigration migration = loaded.migrations().get(0);
        MigrationResourceException readLimit = assertThrows(
                MigrationResourceException.class, () -> migration.readAllBytes(10));
        assertTrue(readLimit.getMessage().contains("exceeds read limit 10"), readLimit.getMessage());
        MigrationResourceException copyLimit = assertThrows(
                MigrationResourceException.class,
                () -> migration.copyTo(new ByteArrayOutputStream(), 10));
        assertTrue(copyLimit.getMessage().contains("exceeds read limit 10"), copyLimit.getMessage());

        // A classpath resource changing after load is still rejected on read.
        byte[] mutated = V1_CONTENT.getBytes(StandardCharsets.UTF_8).clone();
        mutated[0] = 'X';
        valid.put(FIXTURE_ROOT + "/" + MIGRATION_ONE, mutated);
        MigrationResourceException changed = assertThrows(
                MigrationResourceException.class, () -> migration.readAllBytes(1_000));
        assertTrue(changed.getMessage().contains("tampered packaged resource " + MIGRATION_ONE),
                changed.getMessage());
    }

    @Test
    void rejectsMissingResourceRootOrInvalidManifestShape() throws Exception {
        Map<String, byte[]> valid = fixtureMap();
        MapClassLoader loader = new MapClassLoader(valid);
        MigrationResourceException missingRoot = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(loader, "does/not/exist"));
        assertTrue(missingRoot.getMessage().contains("missing packaged manifest"), missingRoot.getMessage());

        MigrationResourceException unsafeRoot = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(loader, "../escape"));
        assertTrue(unsafeRoot.getMessage().contains("traversal component"), unsafeRoot.getMessage());

        String manifestText = new String(valid.get(FIXTURE_ROOT + "/manifest.json"), StandardCharsets.UTF_8);
        Map<String, byte[]> badVersion = copyMap(valid);
        badVersion.put(FIXTURE_ROOT + "/manifest.json",
                manifestText.replace("\"schemaVersion\": 1,", "\"schemaVersion\": 2,")
                        .getBytes(StandardCharsets.UTF_8));
        MigrationResourceException versionError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(badVersion), FIXTURE_ROOT));
        assertTrue(versionError.getMessage().contains("unsupported manifest schemaVersion 2"),
                versionError.getMessage());

        Map<String, byte[]> unsortedConfig = copyMap(valid);
        unsortedConfig.put(FIXTURE_ROOT + "/manifest.json",
                manifestText.replace("\"key\": \"app.name\"", "\"key\": \"z.name\"")
                        .getBytes(StandardCharsets.UTF_8));
        MigrationResourceException orderError = assertThrows(
                MigrationResourceException.class,
                () -> MigrationResourceLoader.load(new MapClassLoader(unsortedConfig), FIXTURE_ROOT));
        assertTrue(orderError.getMessage().contains("not strictly sorted"), orderError.getMessage());
    }

    private static List<String> paths(List<PackagedMigration> resources) {
        return resources.stream().map(PackagedMigration::path).toList();
    }

    private static Map<String, byte[]> fixtureMap() throws IOException {
        Map<String, byte[]> resources = new LinkedHashMap<>();
        String[] names = {"manifest.json", MIGRATION_ONE, MIGRATION_TWO, SEED};
        for (String name : names) {
            String resource = FIXTURE_ROOT + "/" + name;
            try (InputStream input = MigrationResourceLoaderTest.class.getClassLoader()
                    .getResourceAsStream(resource)) {
                assertNotNull(input, "fixture resource " + resource);
                resources.put(resource, input.readAllBytes());
            }
        }
        return resources;
    }

    private static Map<String, byte[]> copyMap(Map<String, byte[]> source) {
        Map<String, byte[]> copy = new LinkedHashMap<>();
        for (Map.Entry<String, byte[]> entry : source.entrySet()) {
            copy.put(entry.getKey(), entry.getValue().clone());
        }
        return copy;
    }

    private static final class MapClassLoader extends ClassLoader {
        private final Map<String, byte[]> resources;

        MapClassLoader(Map<String, byte[]> resources) {
            super(null);
            this.resources = resources;
        }

        @Override
        public InputStream getResourceAsStream(String name) {
            byte[] bytes = resources.get(name);
            return bytes == null ? null : new ByteArrayInputStream(bytes);
        }
    }
}

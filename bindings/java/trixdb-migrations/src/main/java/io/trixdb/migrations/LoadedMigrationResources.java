package io.trixdb.migrations;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Map;

/** Validated migration resource metadata and ordered classpath resources. */
public final class LoadedMigrationResources {
    private final String schema;
    private final int schemaVersion;
    private final String dialect;
    private final Map<String, String> config;
    private final List<FormatDependency> formatDependencies;
    private final List<PackagedMigration> migrations;
    private final List<PackagedMigration> seeds;
    private final List<PackagedMigration> allResources;
    private final String dialectDigest;
    private final String configDigest;
    private final String formatDependenciesDigest;
    private final String migrationsDigest;
    private final String seedsDigest;
    private final String fingerprint;

    LoadedMigrationResources(
            String schema,
            int schemaVersion,
            String dialect,
            Map<String, String> config,
            List<FormatDependency> formatDependencies,
            List<PackagedMigration> migrations,
            List<PackagedMigration> seeds,
            String dialectDigest,
            String configDigest,
            String formatDependenciesDigest,
            String migrationsDigest,
            String seedsDigest,
            String fingerprint) {
        this.schema = schema;
        this.schemaVersion = schemaVersion;
        this.dialect = dialect;
        this.config = Collections.unmodifiableMap(config);
        this.formatDependencies = List.copyOf(formatDependencies);
        this.migrations = List.copyOf(migrations);
        this.seeds = List.copyOf(seeds);
        List<PackagedMigration> combined = new ArrayList<>(migrations.size() + seeds.size());
        combined.addAll(migrations);
        combined.addAll(seeds);
        this.allResources = Collections.unmodifiableList(combined);
        this.dialectDigest = dialectDigest;
        this.configDigest = configDigest;
        this.formatDependenciesDigest = formatDependenciesDigest;
        this.migrationsDigest = migrationsDigest;
        this.seedsDigest = seedsDigest;
        this.fingerprint = fingerprint;
    }

    public String schema() {
        return schema;
    }

    public int schemaVersion() {
        return schemaVersion;
    }

    /** Normalized SQL dialect: {@code mysql} or {@code oracle}. */
    public String dialect() {
        return dialect;
    }

    public Map<String, String> config() {
        return config;
    }

    public List<FormatDependency> formatDependencies() {
        return formatDependencies;
    }

    /** Migration resources in manifest order (explicit migration version order). */
    public List<PackagedMigration> migrations() {
        return migrations;
    }

    /** Seed resources in manifest order (normalized path order). */
    public List<PackagedMigration> seeds() {
        return seeds;
    }

    /** Migrations followed by seeds in manifest order. */
    public List<PackagedMigration> allResources() {
        return allResources;
    }

    public String dialectDigest() {
        return dialectDigest;
    }

    public String configDigest() {
        return configDigest;
    }

    public String formatDependenciesDigest() {
        return formatDependenciesDigest;
    }

    public String migrationsDigest() {
        return migrationsDigest;
    }

    public String seedsDigest() {
        return seedsDigest;
    }

    public String fingerprint() {
        return fingerprint;
    }
}

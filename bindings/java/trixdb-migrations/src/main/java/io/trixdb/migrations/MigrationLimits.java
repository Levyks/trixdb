package io.trixdb.migrations;

/**
 * Bounds applied while loading and validating packaged migration resources.
 *
 * @param maxManifestBytes maximum accepted manifest size
 * @param maxResourceBytes maximum accepted size of one migration or seed file
 * @param maxTotalBytes maximum accepted total size of all migration and seed files
 * @param maxFiles maximum accepted number of migration and seed files
 */
public record MigrationLimits(
        int maxManifestBytes,
        long maxResourceBytes,
        long maxTotalBytes,
        int maxFiles) {

    public static final int DEFAULT_MAX_MANIFEST_BYTES = 1_048_576;
    public static final long DEFAULT_MAX_RESOURCE_BYTES = 64L * 1024L * 1024L;
    public static final long DEFAULT_MAX_TOTAL_BYTES = 256L * 1024L * 1024L;
    public static final int DEFAULT_MAX_FILES = 4_096;

    public static final MigrationLimits DEFAULT = new MigrationLimits(
            DEFAULT_MAX_MANIFEST_BYTES,
            DEFAULT_MAX_RESOURCE_BYTES,
            DEFAULT_MAX_TOTAL_BYTES,
            DEFAULT_MAX_FILES);

    public MigrationLimits {
        if (maxManifestBytes <= 0) {
            throw new IllegalArgumentException("maxManifestBytes must be positive");
        }
        if (maxResourceBytes < 0) {
            throw new IllegalArgumentException("maxResourceBytes must be non-negative");
        }
        if (maxTotalBytes < 0) {
            throw new IllegalArgumentException("maxTotalBytes must be non-negative");
        }
        if (maxFiles <= 0) {
            throw new IllegalArgumentException("maxFiles must be positive");
        }
    }
}

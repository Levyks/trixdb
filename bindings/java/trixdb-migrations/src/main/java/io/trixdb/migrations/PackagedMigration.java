package io.trixdb.migrations;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.Objects;

/**
 * One validated migration or seed resource entry from a packaged manifest.
 * Streams are reopened from the class loader on demand and revalidated for
 * {@link #readAllBytes(int)} and {@link #copyTo(OutputStream, long)}.
 */
public final class PackagedMigration {
    private static final int BUFFER_SIZE = 8 * 1024;

    private final String path;
    private final long size;
    private final String sha256;
    private final String resourceName;
    private final ClassLoader classLoader;

    PackagedMigration(String path, long size, String sha256, String resourceName, ClassLoader classLoader) {
        this.path = path;
        this.size = size;
        this.sha256 = sha256;
        this.resourceName = resourceName;
        this.classLoader = classLoader;
    }

    public String path() {
        return path;
    }

    public long size() {
        return size;
    }

    public String sha256() {
        return sha256;
    }

    public String resourceName() {
        return resourceName;
    }

    /** Opens a fresh classpath stream for this resource. */
    public InputStream openStream() throws IOException {
        InputStream stream = classLoader.getResourceAsStream(resourceName);
        if (stream == null) {
            throw new MigrationResourceException("missing packaged resource: " + path);
        }
        return stream;
    }

    /**
     * Reads the complete resource into memory with an explicit bound and
     * verifies its size and SHA-256 against the manifest.
     */
    public byte[] readAllBytes(int maxBytes) throws IOException {
        if (maxBytes < 0) {
            throw new IllegalArgumentException("maxBytes must be non-negative");
        }
        if (size > maxBytes) {
            throw new MigrationResourceException(
                    "resource " + path + " size " + size + " exceeds read limit " + maxBytes);
        }
        if (size > Integer.MAX_VALUE - 8) {
            throw new MigrationResourceException("resource " + path + " is too large to materialize in one array");
        }
        ByteArrayOutputStream output = new ByteArrayOutputStream((int) Math.min(size, 64 * 1024));
        copyTo(output, maxBytes);
        return output.toByteArray();
    }

    /**
     * Streams the resource into {@code output} with an explicit bound and
     * verifies its size and SHA-256 against the manifest.
     */
    public void copyTo(OutputStream output, long maxBytes) throws IOException {
        Objects.requireNonNull(output, "output");
        if (maxBytes < 0) {
            throw new IllegalArgumentException("maxBytes must be non-negative");
        }
        if (size > maxBytes) {
            throw new MigrationResourceException(
                    "resource " + path + " size " + size + " exceeds read limit " + maxBytes);
        }
        MessageDigest digest = sha256Digest();
        long count = 0;
        byte[] buffer = new byte[BUFFER_SIZE];
        try (InputStream stream = openStream()) {
            while (true) {
                int read = stream.read(buffer);
                if (read < 0) {
                    break;
                }
                if (read == 0) {
                    continue;
                }
                count += read;
                if (count > size || count > maxBytes) {
                    throw tampered(size, count, sha256, "<exceeded-declared-size>");
                }
                digest.update(buffer, 0, read);
                output.write(buffer, 0, read);
            }
        }
        String actual = hex(digest.digest());
        if (count != size || !actual.equals(sha256)) {
            throw tampered(size, count, sha256, actual);
        }
    }

    private MigrationResourceException tampered(long expectedSize, long actualSize, String expectedHash, String actualHash) {
        return new MigrationResourceException(
                "tampered packaged resource " + path
                        + ": expected size " + expectedSize + " sha256 " + expectedHash
                        + ", found size " + actualSize + " sha256 " + actualHash);
    }

    static MessageDigest sha256Digest() {
        try {
            return MessageDigest.getInstance("SHA-256");
        } catch (NoSuchAlgorithmException exception) {
            throw new IllegalStateException("SHA-256 is required by the Java platform", exception);
        }
    }

    static String hex(byte[] bytes) {
        char[] digits = "0123456789abcdef".toCharArray();
        char[] output = new char[bytes.length * 2];
        for (int i = 0; i < bytes.length; i++) {
            int value = bytes[i] & 0xff;
            output[i * 2] = digits[value >>> 4];
            output[i * 2 + 1] = digits[value & 0x0f];
        }
        return new String(output);
    }
}

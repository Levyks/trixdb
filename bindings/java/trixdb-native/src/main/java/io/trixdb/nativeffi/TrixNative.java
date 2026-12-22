package io.trixdb.nativeffi;

import java.nio.file.Path;
import java.util.Objects;

/**
 * Verified entry point for the BoltFFI-generated TrixDB native bridge.
 *
 * <p>Validates the loaded native library's ABI version on first use so mismatched
 * native artifacts fail fast with a clear diagnostic.</p>
 */
public final class TrixNative {
    public static final int EXPECTED_ABI_VERSION = 4;

    private static volatile boolean verified;

    private TrixNative() {}

    /**
     * Ensures the native library is loaded and its ABI matches this Java artifact.
     */
    public static void ensureLoaded() {
        if (verified) {
            return;
        }
        synchronized (TrixNative.class) {
            if (verified) {
                return;
            }
            int actual = TrixdbFfi.trixdbAbiVersion();
            if (actual != EXPECTED_ABI_VERSION) {
                throw new UnsatisfiedLinkError(
                        "TrixDB native ABI mismatch: expected " + EXPECTED_ABI_VERSION + " but loaded " + actual);
            }
            verified = true;
        }
    }

    public static int abiVersion() {
        ensureLoaded();
        return TrixdbFfi.trixdbAbiVersion();
    }

    public static String engineVersion() {
        ensureLoaded();
        return TrixdbFfi.trixdbEngineVersion();
    }

    public static TrixCancelToken newCancelToken() {
        ensureLoaded();
        return TrixdbFfi.newCancelToken();
    }

    public static TrixDatabase openInMemory() {
        ensureLoaded();
        return TrixdbFfi.openInMemory();
    }

    public static TrixDatabase openFile(Path path) {
        Objects.requireNonNull(path, "path");
        ensureLoaded();
        return TrixdbFfi.openFile(path.toAbsolutePath().toString());
    }

    public static TrixDatabase openFile(Path path, OpenOptions options) {
        Objects.requireNonNull(path, "path");
        Objects.requireNonNull(options, "options");
        ensureLoaded();
        return TrixdbFfi.openFileWithOptions(path.toAbsolutePath().toString(), options);
    }
}

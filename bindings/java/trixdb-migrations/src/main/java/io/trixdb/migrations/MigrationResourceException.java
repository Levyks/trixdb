package io.trixdb.migrations;

import java.io.IOException;

/**
 * Raised when a packaged migration resource tree is missing, malformed,
 * exceeds its configured bounds or does not match its manifest.
 */
public final class MigrationResourceException extends IOException {
    public MigrationResourceException(String message) {
        super(message);
    }

    public MigrationResourceException(String message, Throwable cause) {
        super(message, cause);
    }
}

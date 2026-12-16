package io.trixdb.migrations;

import java.util.Objects;

/** Format dependency identifier and version recorded in a migration manifest. */
public record FormatDependency(String id, String version) {
    public FormatDependency {
        Objects.requireNonNull(id, "id");
        Objects.requireNonNull(version, "version");
        if (id.isEmpty() || version.isEmpty()) {
            throw new IllegalArgumentException("format dependency id and version must not be empty");
        }
    }
}

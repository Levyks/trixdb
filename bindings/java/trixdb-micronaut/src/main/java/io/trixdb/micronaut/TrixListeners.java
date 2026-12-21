package io.trixdb.micronaut;

import io.trixdb.jdbc.TrixServer;
import java.util.Optional;

/** The enabled listeners, owned and closed by the embedded database bean. */
public record TrixListeners(Optional<TrixServer> mysql, Optional<TrixServer> oracle) {}

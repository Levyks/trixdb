package io.trixdb.jdbc;

import io.trixdb.nativeffi.TrixError;
import io.trixdb.nativeffi.TrixTemplate;

import java.sql.SQLException;
import java.util.Objects;

/**
 * Immutable committed cut of an in-memory TrixDB database that forks
 * independent child databases cheaply and safely across concurrent threads.
 */
public final class TrixEmbeddedTemplate implements AutoCloseable {
    private final TrixTemplate template;
    private volatile boolean closed;

    TrixEmbeddedTemplate(TrixTemplate template) {
        this.template = Objects.requireNonNull(template, "template");
    }

    public TrixEmbeddedDatabase fork() throws SQLException {
        if (closed) {
            throw TrixErrorMapper.closed("TrixEmbeddedTemplate");
        }
        try {
            return new TrixEmbeddedDatabase(template.fork());
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    @Override
    public void close() {
        if (closed) {
            return;
        }
        closed = true;
        template.close();
    }
}

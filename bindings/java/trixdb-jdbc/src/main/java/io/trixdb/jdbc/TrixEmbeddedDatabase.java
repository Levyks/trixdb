package io.trixdb.jdbc;

import io.trixdb.nativeffi.SqlDialect;
import io.trixdb.nativeffi.TrixDatabase;
import io.trixdb.nativeffi.TrixError;
import io.trixdb.nativeffi.TrixNative;
import io.trixdb.nativeffi.TrixTemplate;

import java.nio.file.Path;
import java.sql.SQLException;
import java.util.Objects;

/**
 * High-level owned handle to an embedded TrixDB database.
 *
 * <p>Supports direct {@link #dataSource(SqlDialect)} creation and in-memory
 * {@link #template()} capture for fast isolated test forks (B4).</p>
 */
public final class TrixEmbeddedDatabase implements AutoCloseable {
    private final TrixDatabase database;
    private volatile boolean closed;

    TrixEmbeddedDatabase(TrixDatabase database) {
        this.database = Objects.requireNonNull(database, "database");
    }

    public static TrixEmbeddedDatabase inMemory() throws SQLException {
        try {
            return new TrixEmbeddedDatabase(TrixNative.openInMemory());
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    public static TrixEmbeddedDatabase open(Path path) throws SQLException {
        try {
            return new TrixEmbeddedDatabase(TrixNative.openFile(path));
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    public static TrixEmbeddedDatabase open(Path path, boolean immediateDurability) throws SQLException {
        try {
            return new TrixEmbeddedDatabase(TrixNative.openFile(path, immediateDurability));
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    public TrixDataSource dataSource(SqlDialect dialect) {
        return TrixDataSource.forDatabase(database, dialect);
    }

    public TrixEmbeddedTemplate template() throws SQLException {
        ensureOpen();
        try {
            TrixTemplate tpl = database.memoryTemplate();
            return new TrixEmbeddedTemplate(tpl);
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    public long activeSessions() {
        return closed ? 0L : database.activeSessions();
    }

    public void sync() throws SQLException {
        ensureOpen();
        try {
            database.sync();
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    TrixDatabase nativeDatabase() {
        return database;
    }

    private void ensureOpen() throws SQLException {
        if (closed) {
            throw TrixErrorMapper.closed("TrixEmbeddedDatabase");
        }
    }

    @Override
    public void close() throws SQLException {
        if (closed) {
            return;
        }
        closed = true;
        try {
            database.closeChecked();
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        } finally {
            database.close();
        }
    }
}

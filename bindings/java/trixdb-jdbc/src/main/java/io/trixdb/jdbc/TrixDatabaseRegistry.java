package io.trixdb.jdbc;

import io.trixdb.nativeffi.TrixDatabase;
import io.trixdb.nativeffi.TrixError;
import io.trixdb.nativeffi.TrixNative;

import java.nio.file.Path;
import java.sql.SQLException;
import java.util.Map;
import java.util.Objects;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Explicit lifecycle registry for shared named in-memory and file-backed TrixDB
 * databases accessed via JDBC URLs.
 *
 * <p>Dialect belongs to the session, so multiple DataSources or connections
 * (e.g. one Oracle, one MySQL) can share the same underlying database instance.
 * Conflicting open options (such as mismatched durability on the same file path)
 * are rejected explicitly.</p>
 */
public final class TrixDatabaseRegistry {
    private static final TrixDatabaseRegistry DEFAULT = new TrixDatabaseRegistry();

    private final Map<String, SharedEntry> memoryEntries = new ConcurrentHashMap<>();
    private final Map<Path, SharedEntry> fileEntries = new ConcurrentHashMap<>();

    public static TrixDatabaseRegistry defaultRegistry() {
        return DEFAULT;
    }

    public Lease acquire(TrixJdbcUrl url) throws SQLException {
        if (url.isAnonymousMemory()) {
            try {
                TrixDatabase db = TrixNative.openInMemory();
                return new Lease(null, db, null);
            } catch (TrixError err) {
                throw TrixErrorMapper.toSqlException(err);
            }
        }
        if (url.mode() == TrixJdbcUrl.Mode.MEMORY) {
            return acquireNamedMemory(url.target(), url.keepAlive());
        }
        return acquireFile(url.filePath(), url.immediateDurability(), url.keepAlive());
    }

    public Lease acquireNamedMemory(String name, boolean keepAlive) throws SQLException {
        Objects.requireNonNull(name, "name");
        if (name.isBlank()) {
            throw new SQLException("Named memory database requires a non-blank name", "08001");
        }
        synchronized (memoryEntries) {
            SharedEntry existing = memoryEntries.get(name);
            if (existing != null) {
                if (keepAlive) {
                    existing.keepAlive = true;
                }
                existing.refs.incrementAndGet();
                return new Lease(existing, existing.database, () -> releaseMemory(name, existing));
            }
            try {
                TrixDatabase db = TrixNative.openInMemory();
                SharedEntry entry = new SharedEntry(db, true, keepAlive);
                entry.refs.incrementAndGet();
                memoryEntries.put(name, entry);
                return new Lease(entry, db, () -> releaseMemory(name, entry));
            } catch (TrixError err) {
                throw TrixErrorMapper.toSqlException(err);
            }
        }
    }

    public Lease acquireFile(Path path, boolean immediateDurability, boolean keepAlive) throws SQLException {
        Path normalized = path.toAbsolutePath().normalize();
        synchronized (fileEntries) {
            SharedEntry existing = fileEntries.get(normalized);
            if (existing != null) {
                if (existing.immediateDurability != immediateDurability) {
                    throw new SQLException(
                            "Conflicting durability option for open database at " + normalized
                                    + ": existing immediateDurability=" + existing.immediateDurability
                                    + ", requested=" + immediateDurability,
                            "08001");
                }
                if (keepAlive) {
                    existing.keepAlive = true;
                }
                existing.refs.incrementAndGet();
                return new Lease(existing, existing.database, () -> releaseFile(normalized, existing));
            }
            try {
                TrixDatabase db = TrixNative.openFile(normalized, immediateDurability);
                SharedEntry entry = new SharedEntry(db, immediateDurability, keepAlive);
                entry.refs.incrementAndGet();
                fileEntries.put(normalized, entry);
                return new Lease(entry, db, () -> releaseFile(normalized, entry));
            } catch (TrixError err) {
                throw TrixErrorMapper.toSqlException(err);
            }
        }
    }

    private void releaseMemory(String name, SharedEntry entry) {
        synchronized (memoryEntries) {
            if (entry.refs.decrementAndGet() <= 0 && !entry.keepAlive) {
                if (memoryEntries.remove(name, entry)) {
                    safeClose(entry.database);
                }
            }
        }
    }

    private void releaseFile(Path path, SharedEntry entry) {
        synchronized (fileEntries) {
            if (entry.refs.decrementAndGet() <= 0 && !entry.keepAlive) {
                if (fileEntries.remove(path, entry)) {
                    safeClose(entry.database);
                }
            }
        }
    }

    /**
     * Explicitly closes and removes a named in-memory database (even if keepAlive was set).
     */
    public void closeNamedMemory(String name) {
        SharedEntry removed;
        synchronized (memoryEntries) {
            removed = memoryEntries.remove(name);
        }
        if (removed != null) {
            safeClose(removed.database);
        }
    }

    /**
     * Explicitly closes and removes a file-backed database entry.
     */
    public void closeFile(Path path) {
        Path normalized = path.toAbsolutePath().normalize();
        SharedEntry removed;
        synchronized (fileEntries) {
            removed = fileEntries.remove(normalized);
        }
        if (removed != null) {
            safeClose(removed.database);
        }
    }

    public boolean hasNamedMemory(String name) {
        return memoryEntries.containsKey(name);
    }

    public void closeAll() {
        synchronized (memoryEntries) {
            for (SharedEntry entry : memoryEntries.values()) {
                safeClose(entry.database);
            }
            memoryEntries.clear();
        }
        synchronized (fileEntries) {
            for (SharedEntry entry : fileEntries.values()) {
                safeClose(entry.database);
            }
            fileEntries.clear();
        }
    }

    private static void safeClose(TrixDatabase db) {
        try {
            db.closeChecked();
        } catch (RuntimeException ignored) {
        } finally {
            db.close();
        }
    }

    static final class SharedEntry {
        final TrixDatabase database;
        final boolean immediateDurability;
        volatile boolean keepAlive;
        final AtomicInteger refs = new AtomicInteger(0);

        SharedEntry(TrixDatabase database, boolean immediateDurability, boolean keepAlive) {
            this.database = database;
            this.immediateDurability = immediateDurability;
            this.keepAlive = keepAlive;
        }
    }

    public static final class Lease implements AutoCloseable {
        private final SharedEntry entry;
        private final TrixDatabase database;
        private final Runnable releaser;
        private volatile boolean released;

        Lease(SharedEntry entry, TrixDatabase database, Runnable releaser) {
            this.entry = entry;
            this.database = database;
            this.releaser = releaser;
        }

        synchronized Lease retain() {
            if (released || entry == null) throw new IllegalStateException("No shared database");
            entry.refs.incrementAndGet();
            return new Lease(entry, database, releaser);
        }

        public TrixDatabase database() {
            return database;
        }

        @Override
        public void close() {
            if (released) {
                return;
            }
            synchronized (this) {
                if (released) {
                    return;
                }
                released = true;
                if (releaser != null) {
                    releaser.run();
                } else {
                    safeClose(database);
                }
            }
        }
    }
}

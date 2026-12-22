package io.trixdb.jdbc;

import io.trixdb.nativeffi.OpenOptions;
import io.trixdb.nativeffi.SqlDialect;
import io.trixdb.nativeffi.TrixDatabase;
import io.trixdb.nativeffi.TrixError;
import io.trixdb.nativeffi.TrixNative;
import io.trixdb.nativeffi.TrixTemplate;
import io.trixdb.nativeffi.TrixListener;

import java.net.InetSocketAddress;
import java.nio.file.Path;
import java.sql.SQLException;
import java.time.Duration;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Objects;
import java.util.Set;

/**
 * High-level owned handle to an embedded TrixDB database.
 *
 * <p>Supports direct {@link #dataSource(SqlDialect)} creation and in-memory
 * {@link #template()} capture for fast isolated test forks (B4).</p>
 */
public final class TrixEmbeddedDatabase implements AutoCloseable {
    private final TrixDatabase database;
    private final TrixDatabaseRegistry.Lease lease;
    private final Set<TrixServer> servers = new LinkedHashSet<>();
    private volatile boolean closed;

    TrixEmbeddedDatabase(TrixDatabase database) {
        this(database, null);
    }

    private TrixEmbeddedDatabase(TrixDatabase database, TrixDatabaseRegistry.Lease lease) {
        this.lease = lease;
        this.database = Objects.requireNonNull(database, "database");
    }

    public static TrixEmbeddedDatabase inMemory() throws SQLException {
        try {
            return new TrixEmbeddedDatabase(TrixNative.openInMemory());
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    /**
     * Pins a database in the driver's default registry. Use a trusted file or named
     * memory URL to share a pool's database. Anonymous memory URLs remain private.
     * This administrative handle does not create an authenticated JDBC session.
     */
    public static TrixEmbeddedDatabase open(String jdbcUrl) throws SQLException {
        TrixJdbcUrl url = TrixJdbcUrl.parse(jdbcUrl, null);
        if (url.isAnonymousMemory()) return inMemory();
        var lease = TrixDatabaseRegistry.defaultRegistry().acquire(url);
        return new TrixEmbeddedDatabase(lease.database(), lease);
    }

    public static TrixEmbeddedDatabase open(Path path) throws SQLException {
        try {
            return new TrixEmbeddedDatabase(TrixNative.openFile(path));
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    public static TrixEmbeddedDatabase open(Path path, OpenOptions options) throws SQLException {
        try {
            return new TrixEmbeddedDatabase(TrixNative.openFile(path, options));
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    public TrixDataSource dataSource(SqlDialect dialect) {
        return new TrixDataSource(this, dialect);
    }

    synchronized TrixDatabaseRegistry.Lease borrow() throws SQLException {
        ensureOpen();
        return lease == null ? new TrixDatabaseRegistry.Lease(null, database, () -> {}) : lease.retain();
    }

    /** Creates a DBA user if that name does not exist. Existing users are unchanged. */
    public synchronized void ensureBootstrapAdmin(String user, String password) throws SQLException {
        ensureOpen();
        Objects.requireNonNull(user, "user");
        Objects.requireNonNull(password, "password");
        try {
            database.ensureBootstrapAdmin(user, password);
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    /** Starts a catalog-authenticated MySQL listener on an available loopback port. */
    public TrixServer serveMysql() throws SQLException {
        return serveMysql(loopback());
    }

    /** Starts a catalog-authenticated MySQL listener on the specified address. */
    public synchronized TrixServer serveMysql(InetSocketAddress address) throws SQLException {
        ensureOpen();
        try {
            return register(database.serveMysql(socketAddress(address)));
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    /** Starts a catalog-authenticated Oracle listener on an available loopback port. */
    public TrixServer serveOracle() throws SQLException {
        return serveOracle(loopback(), "TRIXDB");
    }

    /** Starts an Oracle listener with the default {@code TRIXDB} service name. */
    public TrixServer serveOracle(InetSocketAddress address) throws SQLException {
        return serveOracle(address, "TRIXDB");
    }

    /** Starts a catalog-authenticated Oracle listener with the given service name. */
    public synchronized TrixServer serveOracle(InetSocketAddress address, String serviceName) throws SQLException {
        return serveOracle(address, serviceName, false);
    }

    /**
     * Starts an Oracle listener. When {@code timestampsAsDate} is true, all
     * zone-less timestamp results (including Oracle TIMESTAMP) are exposed as
     * Oracle DATE, which retains seconds and omits fractional seconds.
     * Timestamp values with time zones retain their native representation.
     */
    public synchronized TrixServer serveOracle(InetSocketAddress address, String serviceName,
                                               boolean timestampsAsDate) throws SQLException {
        ensureOpen();
        Objects.requireNonNull(serviceName, "serviceName");
        try {
            return register(timestampsAsDate
                    ? database.serveTnsWithTimestampsAsDate(socketAddress(address), serviceName, true)
                    : database.serveTns(socketAddress(address), serviceName));
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        }
    }

    private static InetSocketAddress loopback() {
        return new InetSocketAddress("127.0.0.1", 0);
    }

    private static String socketAddress(InetSocketAddress address) {
        Objects.requireNonNull(address, "address");
        if (address.isUnresolved()) {
            throw new IllegalArgumentException("Listener address must be resolved");
        }
        String host = address.getAddress().getHostAddress();
        return (host.indexOf(':') >= 0 ? "[" + host + "]" : host) + ":" + address.getPort();
    }

    private TrixServer register(TrixListener listener) throws SQLException {
        try {
            TrixServer server = new TrixServer(this, listener);
            servers.add(server);
            return server;
        } catch (SQLException | RuntimeException err) {
            listener.close();
            throw err;
        }
    }

    synchronized void closeServer(TrixServer server, Duration grace) throws SQLException {
        if (!servers.remove(server)) {
            return;
        }
        try {
            server.listener().closeChecked(grace.toMillis());
        } catch (TrixError err) {
            throw TrixErrorMapper.toSqlException(err);
        } finally {
            server.listener().close();
        }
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
    public synchronized void close() throws SQLException {
        if (closed) {
            return;
        }
        closed = true;
        SQLException failure = null;
        for (TrixServer server : List.copyOf(servers)) {
            try {
                closeServer(server, TrixServer.DEFAULT_GRACE);
            } catch (SQLException err) {
                if (failure == null) failure = err;
                else failure.addSuppressed(err);
            }
        }
        if (lease != null) {
            lease.close();
            if (failure != null) throw failure;
            return;
        }
        try {
            database.closeChecked();
        } catch (TrixError err) {
            SQLException mapped = TrixErrorMapper.toSqlException(err);
            if (failure == null) failure = mapped;
            else failure.addSuppressed(mapped);
        } finally {
            database.close();
        }
        if (failure != null) throw failure;
    }
}

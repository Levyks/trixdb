package io.trixdb.jdbc;

import io.trixdb.nativeffi.SessionOptions;
import io.trixdb.nativeffi.SqlDialect;
import io.trixdb.nativeffi.TrixError;
import io.trixdb.nativeffi.TrixSession;

import javax.sql.DataSource;
import java.io.PrintWriter;
import java.sql.Connection;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.util.Objects;
import java.util.Optional;
import java.util.Properties;
import java.util.logging.Logger;

/**
 * Directly constructible JDBC {@link DataSource} for embedded TrixDB.
 *
 * <p>Can be configured via a JDBC URL (including bean setters for Spring/Hikari)
 * or bound directly to an owned {@link TrixEmbeddedDatabase} instance (keeping
 * the database alive even when zero connections are open).</p>
 */
public final class TrixDataSource implements DataSource, AutoCloseable {
    private static final Logger PARENT_LOGGER = Logger.getLogger("io.trixdb.jdbc");

    private String url;
    private SqlDialect dialect;
    private String user;
    private String password;
    private String schema;
    private Boolean autoCommit;
    private Boolean readOnly;
    private Boolean strictVendor;
    private int fetchSize = 512;
    private int loginTimeout;
    private PrintWriter logWriter;

    private final TrixEmbeddedDatabase directDatabase;
    private TrixDatabaseRegistry registry = TrixDatabaseRegistry.defaultRegistry();
    private TrixDatabaseRegistry.Lease pinnedLease;
    private volatile boolean closed;

    public TrixDataSource() {
        this.directDatabase = null;
    }

    public TrixDataSource(String url) {
        this.directDatabase = null;
        this.url = Objects.requireNonNull(url, "url");
    }

    TrixDataSource(TrixEmbeddedDatabase directDatabase, SqlDialect dialect) {
        this.directDatabase = Objects.requireNonNull(directDatabase, "directDatabase");
        this.dialect = Objects.requireNonNull(dialect, "dialect");
        this.url = "jdbc:trixdb:mem:?dialect=" + (dialect == SqlDialect.ORACLE ? "oracle" : "mysql");
    }

    public String getUrl() { return url; }
    public void setUrl(String url) { this.url = url; }

    public SqlDialect getDialect() { return dialect; }
    public void setDialect(SqlDialect dialect) { this.dialect = dialect; }

    public String getUser() { return user; }
    public void setUser(String user) { this.user = user; }

    public String getPassword() { return password; }
    public void setPassword(String password) { this.password = password; }

    public String getSchema() { return schema; }
    public void setSchema(String schema) { this.schema = schema; }

    public Boolean getAutoCommit() { return autoCommit; }
    public void setAutoCommit(Boolean autoCommit) { this.autoCommit = autoCommit; }

    public Boolean getReadOnly() { return readOnly; }
    public void setReadOnly(Boolean readOnly) { this.readOnly = readOnly; }
    public Boolean getStrictVendor() { return strictVendor; }
    /** Hide TrixDB's extensions to the vendor's SQL. */
    public void setStrictVendor(Boolean strictVendor) { this.strictVendor = strictVendor; }

    public int getFetchSize() { return fetchSize; }
    public void setFetchSize(int fetchSize) { this.fetchSize = fetchSize; }

    public void setRegistry(TrixDatabaseRegistry registry) {
        this.registry = Objects.requireNonNull(registry, "registry");
    }

    @Override
    public Connection getConnection() throws SQLException {
        return getConnection(this.user, this.password);
    }

    @Override
    public Connection getConnection(String username, String pwd) throws SQLException {
        if (closed) {
            throw TrixErrorMapper.closed("TrixDataSource");
        }
        if (directDatabase != null) {
            return openDirectConnection(username, pwd);
        }
        if (url == null || url.isBlank()) {
            throw new SQLException("TrixDataSource url must be configured", "08001");
        }
        Properties props = new Properties();
        if (dialect != null) {
            props.setProperty("dialect", dialect == SqlDialect.ORACLE ? "oracle" : "mysql");
        }
        if (schema != null) {
            props.setProperty("schema", schema);
        }
        if (username != null) {
            props.setProperty("user", username);
        }
        if (pwd != null) {
            props.setProperty("password", pwd);
        }
        if (autoCommit != null) {
            props.setProperty("autoCommit", autoCommit.toString());
        }
        if (readOnly != null) {
            props.setProperty("readOnly", readOnly.toString());
        }
        if (strictVendor != null) {
            props.setProperty("strictVendor", strictVendor.toString());
        }
        props.setProperty("fetchSize", Integer.toString(fetchSize));

        TrixJdbcUrl parsed = TrixJdbcUrl.parse(url, props);
        // Pin a lease on the DataSource for non-anonymous URLs so the database
        // stays alive across zero-connection intervals until the DataSource
        // itself is closed. Never keep a pin acquired for a connection attempt
        // that then failed.
        boolean createdPin = false;
        if (!parsed.isAnonymousMemory()) {
            synchronized (this) {
                if (pinnedLease == null) {
                    pinnedLease = registry.acquire(parsed);
                    createdPin = true;
                }
            }
        }
        try {
            return TrixDriver.openConnection(parsed, registry);
        } catch (SQLException | RuntimeException ex) {
            if (createdPin) {
                synchronized (this) {
                    if (pinnedLease != null) {
                        pinnedLease.close();
                        pinnedLease = null;
                    }
                }
            }
            throw ex;
        }
    }

    private Connection openDirectConnection(String username, String pwd) throws SQLException {
        boolean ac = autoCommit != null ? autoCommit : true;
        boolean ro = readOnly != null && readOnly;
        SessionOptions options = new SessionOptions(
                dialect,
                TrixJdbcUrl.initialSchema(dialect, schema),
                Optional.ofNullable(username),
                Optional.of(ac),
                ro,
                Optional.empty(),
                Optional.empty(),
                strictVendor != null && strictVendor);
        var lease = directDatabase.borrow();
        try {
            var database = lease.database();
            TrixSession session;
            if (username != null && pwd != null) {
                session = database.authenticateAndConnect(username, pwd, options);
            } else if (username != null) {
                session = database.login(options);
            } else {
                session = database.connect(options);
            }
            return new TrixConnection(url, database, session, dialect, ac, ro, fetchSize, lease::close);
        } catch (TrixError err) {
            lease.close();
            throw TrixErrorMapper.toSqlException(err);
        } catch (RuntimeException err) {
            lease.close();
            throw err;
        }
    }

    @Override
    public void close() {
        if (closed) {
            return;
        }
        closed = true;
        synchronized (this) {
            if (pinnedLease != null) {
                pinnedLease.close();
                pinnedLease = null;
            }
        }
    }

    @Override
    public PrintWriter getLogWriter() { return logWriter; }

    @Override
    public void setLogWriter(PrintWriter out) { this.logWriter = out; }

    @Override
    public void setLoginTimeout(int seconds) { this.loginTimeout = seconds; }

    @Override
    public int getLoginTimeout() { return loginTimeout; }

    @Override
    public Logger getParentLogger() throws SQLFeatureNotSupportedException { return PARENT_LOGGER; }

    @Override
    public <T> T unwrap(Class<T> iface) throws SQLException {
        if (iface.isInstance(this)) {
            return iface.cast(this);
        }
        throw new SQLException("Not a wrapper for " + iface.getName());
    }

    @Override
    public boolean isWrapperFor(Class<?> iface) {
        return iface.isInstance(this);
    }
}

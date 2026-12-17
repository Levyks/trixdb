package io.trixdb.jdbc;

import io.trixdb.nativeffi.SessionOptions;
import io.trixdb.nativeffi.TrixError;
import io.trixdb.nativeffi.TrixSession;

import java.sql.Connection;
import java.sql.Driver;
import java.sql.DriverManager;
import java.sql.DriverPropertyInfo;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.util.Properties;
import java.util.logging.Logger;

/**
 * Embedded JDBC 4.3 {@link Driver} for TrixDB.
 *
 * <p>Registered automatically via {@code META-INF/services/java.sql.Driver} and
 * static initialization. Connects directly to the synchronous in-process Rust
 * engine without sockets or wire protocols.</p>
 */
public final class TrixDriver implements Driver {
    public static final int MAJOR_VERSION = 0;
    public static final int MINOR_VERSION = 1;

    private static final Logger PARENT_LOGGER = Logger.getLogger("io.trixdb.jdbc");

    static {
        try {
            DriverManager.registerDriver(new TrixDriver());
        } catch (SQLException e) {
            throw new ExceptionInInitializerError(e);
        }
    }

    @Override
    public Connection connect(String url, Properties info) throws SQLException {
        if (!acceptsURL(url)) {
            return null;
        }
        TrixJdbcUrl parsed = TrixJdbcUrl.parse(url, info);
        return openConnection(parsed, TrixDatabaseRegistry.defaultRegistry());
    }

    static TrixConnection openConnection(TrixJdbcUrl parsed, TrixDatabaseRegistry registry) throws SQLException {
        TrixDatabaseRegistry.Lease lease = registry.acquire(parsed);
        try {
            SessionOptions options = parsed.toSessionOptions();
            TrixSession session;
            if (parsed.user() != null && parsed.password() != null) {
                session = lease.database().authenticateAndConnect(parsed.user(), parsed.password(), options);
            } else if (parsed.user() != null) {
                session = lease.database().login(options);
            } else {
                session = lease.database().connect(options);
            }
            return new TrixConnection(
                    parsed.rawUrl(),
                    lease.database(),
                    session,
                    parsed.dialect(),
                    parsed.autoCommit(),
                    parsed.readOnly(),
                    parsed.fetchSize(),
                    lease::close);
        } catch (TrixError err) {
            lease.close();
            throw TrixErrorMapper.toSqlException(err);
        } catch (RuntimeException ex) {
            lease.close();
            throw ex;
        }
    }

    @Override
    public boolean acceptsURL(String url) {
        return TrixJdbcUrl.accepts(url);
    }

    @Override
    public DriverPropertyInfo[] getPropertyInfo(String url, Properties info) {
        DriverPropertyInfo dialect = new DriverPropertyInfo("dialect", "mysql");
        dialect.choices = new String[]{"mysql", "oracle"};
        dialect.description = "SQL dialect profile for the session";

        DriverPropertyInfo schema = new DriverPropertyInfo("schema", null);
        schema.description = "Initial schema";

        DriverPropertyInfo user = new DriverPropertyInfo("user", null);
        user.description = "Database user";

        DriverPropertyInfo password = new DriverPropertyInfo("password", null);
        password.description = "Database password";

        DriverPropertyInfo autoCommit = new DriverPropertyInfo("autoCommit", "true");
        autoCommit.choices = new String[]{"true", "false"};

        DriverPropertyInfo fetchSize = new DriverPropertyInfo("fetchSize", "512");
        fetchSize.description = "Default row batch size per native fetch";

        return new DriverPropertyInfo[]{dialect, schema, user, password, autoCommit, fetchSize};
    }

    @Override
    public int getMajorVersion() {
        return MAJOR_VERSION;
    }

    @Override
    public int getMinorVersion() {
        return MINOR_VERSION;
    }

    @Override
    public boolean jdbcCompliant() {
        return false;
    }

    @Override
    public Logger getParentLogger() throws SQLFeatureNotSupportedException {
        return PARENT_LOGGER;
    }
}

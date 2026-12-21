package io.trixdb.micronaut;

import io.micronaut.context.annotation.Bean;
import io.micronaut.context.annotation.Context;
import io.micronaut.context.annotation.Factory;
import io.micronaut.context.annotation.Requires;
import io.micronaut.context.annotation.Value;
import io.micronaut.context.env.Environment;
import io.trixdb.jdbc.TrixEmbeddedDatabase;
import io.trixdb.jdbc.TrixJdbcUrl;
import io.trixdb.jdbc.TrixServer;
import jakarta.inject.Named;
import java.net.InetSocketAddress;
import java.sql.SQLException;
import java.util.Optional;
import javax.sql.DataSource;

/** Shares the default TrixDB datasource with embedded and network clients. */
@Factory
@Requires(property = "datasources.default.url", pattern = "jdbc:trixdb:.*")
public final class TrixDatabaseFactory {
    @Context
    @Bean(preDestroy = "close")
    TrixEmbeddedDatabase database(@Value("${datasources.default.url}") String url) throws SQLException {
        if (TrixJdbcUrl.parse(url, null).isAnonymousMemory()) {
            throw new IllegalArgumentException("Use a named jdbc:trixdb:mem:name or file URL for the default pool");
        }
        return TrixEmbeddedDatabase.open(url);
    }

    // Micronaut Flyway runs synchronously in the DataSource bean-created hook.
    // Resolving the actual pool here prevents binding a socket during migration.
    @Context
    TrixListeners listeners(TrixEmbeddedDatabase database, @Named("default") DataSource pool,
                            Environment env) throws SQLException {
        TrixServer mysql = null;
        TrixServer oracle = null;
        try {
            if (env.getProperty("trixdb.listeners.mysql.enabled", Boolean.class, false)) {
                mysql = database.serveMysql(address(env, "mysql"));
            }
            if (env.getProperty("trixdb.listeners.oracle.enabled", Boolean.class, false)) {
                oracle = database.serveOracle(address(env, "oracle"),
                        env.getProperty("trixdb.listeners.oracle.service-name", String.class, "TRIXDB"),
                        env.getProperty("trixdb.listeners.oracle.timestamps-as-date", Boolean.class, false));
            }
            return new TrixListeners(Optional.ofNullable(mysql), Optional.ofNullable(oracle));
        } catch (SQLException | RuntimeException failure) {
            if (mysql != null) {
                try { mysql.close(); } catch (SQLException ex) { failure.addSuppressed(ex); }
            }
            throw failure;
        }
    }

    private static InetSocketAddress address(Environment env, String protocol) {
        String prefix = "trixdb.listeners." + protocol;
        return new InetSocketAddress(env.getProperty(prefix + ".host", String.class, "127.0.0.1"),
                env.getProperty(prefix + ".port", Integer.class, 0));
    }
}

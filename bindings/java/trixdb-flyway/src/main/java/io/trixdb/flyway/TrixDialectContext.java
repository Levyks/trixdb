package io.trixdb.flyway;

import io.trixdb.jdbc.TrixConnection;
import io.trixdb.jdbc.TrixJdbcUrl;
import io.trixdb.nativeffi.SqlDialect;

import java.sql.Connection;
import java.sql.SQLException;
import java.util.Collections;
import java.util.Map;
import java.util.Properties;
import java.util.WeakHashMap;
import org.flywaydb.core.api.FlywayException;
import org.flywaydb.core.api.configuration.Configuration;

/**
 * Immutable dialect selection for one Flyway configuration.
 *
 * <p>The profile is read from the actual TrixDB JDBC connection through the
 * public unwrap contract (which also works through pooled Hikari proxies).
 * The parsed {@code jdbc:trixdb:} URL is used only when Flyway needs a parser
 * before the database object exists (for example {@code initSql}) or when the
 * connection is not yet available.</p>
 */
final class TrixDialectContext {
    private static final Map<Configuration, TrixDialect> BY_CONFIGURATION =
            Collections.synchronizedMap(new WeakHashMap<>());

    private TrixDialectContext() {}

    static TrixDialect remember(Configuration configuration, TrixDialect dialect) {
        if (configuration != null && dialect != null) {
            BY_CONFIGURATION.put(configuration, dialect);
        }
        return dialect;
    }

    static TrixDialect peek(Configuration configuration) {
        return configuration == null ? null : BY_CONFIGURATION.get(configuration);
    }

    static TrixDialect resolve(Configuration configuration) {
        TrixDialect known = peek(configuration);
        if (known != null) {
            return known;
        }
        TrixDialect fromUrl = fromUrl(configuration == null ? null : configuration.getUrl());
        if (fromUrl != null) {
            return remember(configuration, fromUrl);
        }
        if (configuration != null && configuration.getDataSource() != null) {
            try (Connection connection = configuration.getDataSource().getConnection()) {
                TrixDialect fromConnection = fromConnection(connection);
                if (fromConnection != null) {
                    return remember(configuration, fromConnection);
                }
            } catch (SQLException e) {
                throw new FlywayException(
                        "Unable to determine TrixDB dialect from the configured connection", e);
            }
        }
        throw new FlywayException(
                "Unable to determine TrixDB dialect: the configured DataSource did not yield a TrixDB connection");
    }

    static TrixDialect fromConnection(Connection connection) {
        if (connection == null) {
            return null;
        }
        try {
            if (connection.isWrapperFor(TrixConnection.class)) {
                TrixConnection trix = connection.unwrap(TrixConnection.class);
                return fromSqlDialect(trix.getDialect());
            }
        } catch (SQLException ignored) {
            // Not a TrixDB connection or a wrapper that does not expose it.
        }
        return null;
    }

    static TrixDialect fromUrl(String url) {
        if (url == null || !TrixJdbcUrl.accepts(url)) {
            return null;
        }
        try {
            return fromSqlDialect(TrixJdbcUrl.parse(url, new Properties()).dialect());
        } catch (SQLException e) {
            throw new FlywayException("Invalid TrixDB JDBC URL: " + e.getMessage(), e);
        }
    }

    private static TrixDialect fromSqlDialect(SqlDialect dialect) {
        return dialect == SqlDialect.ORACLE ? TrixDialect.ORACLE : TrixDialect.MY_SQL;
    }

    enum TrixDialect {
        MY_SQL,
        ORACLE;

        boolean isOracle() {
            return this == ORACLE;
        }

        String openQuote() {
            return this == ORACLE ? "\"" : "`";
        }
    }
}

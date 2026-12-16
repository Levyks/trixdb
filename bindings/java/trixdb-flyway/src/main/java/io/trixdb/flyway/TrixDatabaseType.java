package io.trixdb.flyway;

import org.flywaydb.core.api.ResourceProvider;
import org.flywaydb.core.api.configuration.Configuration;
import org.flywaydb.core.internal.database.base.BaseDatabaseType;
import org.flywaydb.core.internal.database.base.Database;
import org.flywaydb.core.internal.jdbc.JdbcConnectionFactory;
import org.flywaydb.core.internal.jdbc.StatementInterceptor;
import org.flywaydb.core.internal.parser.Parser;
import org.flywaydb.core.internal.parser.ParsingContext;

import java.sql.Connection;
import java.sql.Types;

/**
 * Flyway {@link BaseDatabaseType} plugin for embedded TrixDB (supporting both
 * MySQL and Oracle session dialects).
 */
public final class TrixDatabaseType extends BaseDatabaseType {

    @Override
    public String getName() {
        return "TrixDB";
    }

    @Override
    public int getNullType() {
        return Types.VARCHAR;
    }

    @Override
    public boolean handlesJDBCUrl(String url) {
        return url != null && url.startsWith("jdbc:trixdb:");
    }

    @Override
    public String getDriverClass(String url, ClassLoader classLoader) {
        return "io.trixdb.jdbc.TrixDriver";
    }

    @Override
    public boolean handlesDatabaseProductNameAndVersion(
            String databaseProductName,
            String databaseProductVersion,
            Connection connection) {
        return databaseProductName != null && databaseProductName.startsWith("TrixDB");
    }

    @Override
    public Database<TrixFlywayConnection> createDatabase(
            Configuration configuration,
            JdbcConnectionFactory jdbcConnectionFactory,
            StatementInterceptor statementInterceptor) {
        return new TrixFlywayDatabase(configuration, jdbcConnectionFactory, statementInterceptor);
    }

    @Override
    public Parser createParser(
            Configuration configuration,
            ResourceProvider resourceProvider,
            ParsingContext parsingContext) {
        return new TrixFlywayParser(configuration, parsingContext);
    }
}

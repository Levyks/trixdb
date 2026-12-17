package io.trixdb.flyway;

import java.sql.Connection;
import java.sql.Types;
import org.flywaydb.core.api.ResourceProvider;
import org.flywaydb.core.api.configuration.Configuration;
import org.flywaydb.core.internal.callback.CallbackExecutor;
import org.flywaydb.core.internal.database.base.BaseDatabaseType;
import org.flywaydb.core.internal.database.base.Database;
import org.flywaydb.core.internal.jdbc.JdbcConnectionFactory;
import org.flywaydb.core.internal.jdbc.JdbcTemplate;
import org.flywaydb.core.internal.jdbc.StatementInterceptor;
import org.flywaydb.core.internal.parser.Parser;
import org.flywaydb.core.internal.parser.ParsingContext;
import org.flywaydb.core.internal.sqlscript.DefaultSqlScriptExecutor;
import org.flywaydb.core.internal.sqlscript.SqlScriptExecutor;
import org.flywaydb.core.internal.sqlscript.SqlScriptExecutorFactory;
import org.flywaydb.database.mysql.MySQLParser;
import org.flywaydb.database.oracle.OracleParser;
import org.flywaydb.database.oracle.OracleSqlScriptExecutor;

/**
 * Flyway discovery adapter for embedded TrixDB.
 *
 * <p>Keeps Flyway's product name ({@code TrixDB}) and URL scheme
 * ({@code jdbc:trixdb:}). Script parsing and Oracle script execution are
 * delegated to Flyway's pinned vendor modules; the profile is carried from the
 * actual connection.</p>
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
    public Database createDatabase(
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
        TrixDialectContext.TrixDialect dialect = TrixDialectContext.resolve(configuration);
        if (dialect.isOracle()) {
            return new OracleParser(configuration, parsingContext);
        }
        return new MySQLParser(configuration, parsingContext);
    }

    @Override
    public SqlScriptExecutorFactory createSqlScriptExecutorFactory(
            JdbcConnectionFactory jdbcConnectionFactory,
            CallbackExecutor callbackExecutor,
            StatementInterceptor statementInterceptor) {
        boolean supportsBatch = jdbcConnectionFactory.isSupportsBatch();
        final TrixDatabaseType self = this;
        return new SqlScriptExecutorFactory() {
            @Override
            public SqlScriptExecutor createSqlScriptExecutor(
                    Connection connection,
                    boolean undo,
                    boolean batch,
                    boolean outputQueryResults) {
                TrixDialectContext.TrixDialect dialect =
                        TrixDialectContext.fromConnection(connection);
                if (dialect == null) {
                    throw new org.flywaydb.core.api.FlywayException(
                            "Unable to determine TrixDB dialect from the JDBC connection");
                }
                boolean effectiveBatch = supportsBatch && batch;
                JdbcTemplate template = new JdbcTemplate(connection, self);
                if (dialect.isOracle()) {
                    return new OracleSqlScriptExecutor(
                            template, callbackExecutor, undo, effectiveBatch,
                            outputQueryResults, statementInterceptor);
                }
                return new DefaultSqlScriptExecutor(
                        template, callbackExecutor, undo, effectiveBatch,
                        outputQueryResults, statementInterceptor);
            }
        };
    }
}

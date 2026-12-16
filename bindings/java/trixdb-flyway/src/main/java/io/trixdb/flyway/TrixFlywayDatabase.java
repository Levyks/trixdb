package io.trixdb.flyway;

import org.flywaydb.core.api.configuration.Configuration;
import org.flywaydb.core.internal.database.base.Database;
import org.flywaydb.core.internal.database.base.Table;
import org.flywaydb.core.internal.jdbc.JdbcConnectionFactory;
import org.flywaydb.core.internal.jdbc.StatementInterceptor;

import java.sql.Connection;
import java.sql.SQLException;

final class TrixFlywayDatabase extends Database<TrixFlywayConnection> {
    private final boolean oracleDialect;

    TrixFlywayDatabase(
            Configuration configuration,
            JdbcConnectionFactory jdbcConnectionFactory,
            StatementInterceptor statementInterceptor) {
        super(configuration, jdbcConnectionFactory, statementInterceptor);
        boolean isOra = false;
        try {
            String quote = jdbcMetaData.getIdentifierQuoteString();
            isOra = "\"".equals(quote);
        } catch (SQLException ignored) {
        }
        this.oracleDialect = isOra;
    }

    boolean isOracleDialect() {
        return oracleDialect;
    }

    @Override
    protected TrixFlywayConnection doGetConnection(Connection connection) {
        return new TrixFlywayConnection(this, connection);
    }

    @Override
    public void ensureSupported(Configuration configuration) {
        // All TrixDB embedded versions are supported
    }

    @Override
    public boolean supportsDdlTransactions() {
        return false;
    }

    @Override
    public String getBooleanTrue() {
        return "1";
    }

    @Override
    public String getBooleanFalse() {
        return "0";
    }

    @Override
    public String getOpenQuote() {
        return oracleDialect ? "\"" : "`";
    }

    @Override
    public String getCloseQuote() {
        return oracleDialect ? "\"" : "`";
    }

    @Override
    public boolean catalogIsSchema() {
        return false;
    }

    @Override
    public boolean useSingleConnection() {
        return true;
    }

    @Override
    public String getRawCreateScript(Table table, boolean baseline) {
        String createSql;
        if (oracleDialect) {
            createSql = "CREATE TABLE " + table + " ("
                    + "\"installed_rank\" NUMBER(10) NOT NULL, "
                    + "\"version\" VARCHAR2(50), "
                    + "\"description\" VARCHAR2(200) NOT NULL, "
                    + "\"type\" VARCHAR2(20) NOT NULL, "
                    + "\"script\" VARCHAR2(1000) NOT NULL, "
                    + "\"checksum\" NUMBER(10), "
                    + "\"installed_by\" VARCHAR2(100) NOT NULL, "
                    + "\"installed_on\" TIMESTAMP DEFAULT SYSTIMESTAMP NOT NULL, "
                    + "\"execution_time\" NUMBER(10) NOT NULL, "
                    + "\"success\" NUMBER(1) NOT NULL, "
                    + "PRIMARY KEY (\"installed_rank\")"
                    + ");\n";
        } else {
            createSql = "CREATE TABLE " + table + " ("
                    + "`installed_rank` INT NOT NULL, "
                    + "`version` VARCHAR(50), "
                    + "`description` VARCHAR(200) NOT NULL, "
                    + "`type` VARCHAR(20) NOT NULL, "
                    + "`script` VARCHAR(1000) NOT NULL, "
                    + "`checksum` INT, "
                    + "`installed_by` VARCHAR(100) NOT NULL, "
                    + "`installed_on` TIMESTAMP NOT NULL DEFAULT NOW(), "
                    + "`execution_time` INT NOT NULL, "
                    + "`success` BOOLEAN NOT NULL, "
                    + "PRIMARY KEY (`installed_rank`)"
                    + ");\n";
        }
        return createSql + (baseline ? getBaselineStatement(table) + ";\n" : "");
    }

    @Override
    public String getSelectStatement(Table table) {
        return "SELECT " + quote("installed_rank") + ", " + quote("version") + ", "
                + quote("description") + ", " + quote("type") + ", " + quote("script") + ", "
                + quote("checksum") + ", " + quote("installed_on") + ", " + quote("installed_by") + ", "
                + quote("execution_time") + ", " + quote("success") + " "
                + "FROM " + table + " "
                + "WHERE " + quote("installed_rank") + " > ? "
                + "ORDER BY " + quote("installed_rank");
    }

    @Override
    public String getInsertStatement(Table table) {
        return "INSERT INTO " + table + " ("
                + quote("installed_rank") + ", " + quote("version") + ", "
                + quote("description") + ", " + quote("type") + ", " + quote("script") + ", "
                + quote("checksum") + ", " + quote("installed_by") + ", "
                + quote("execution_time") + ", " + quote("success") + ") "
                + "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)";
    }
}

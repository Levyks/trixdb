package io.trixdb.flyway;

import java.sql.Connection;
import java.sql.SQLException;
import org.flywaydb.core.api.configuration.Configuration;
import org.flywaydb.core.internal.database.base.Database;
import org.flywaydb.core.internal.database.base.Table;
import org.flywaydb.core.internal.jdbc.JdbcConnectionFactory;
import org.flywaydb.core.internal.jdbc.StatementInterceptor;

/**
 * Flyway {@link Database} implementation for embedded TrixDB.
 *
 * <p>Flyway's history-table DML (select, insert, update, delete, baseline)
 * is inherited from {@link Database} rather than reimplemented. The vendor
 * {@code MySQLSchema}/{@code OracleSchema} implementations are not usable as
 * is: their constructors are package-private and their SQL probes reference
 * dictionary relations or columns TrixDB does not expose (MySQL
 * triggers/routines/events/sequences, Oracle {@code ALL_MVIEW_LOGS},
 * {@code ALL_DIMENSIONS}, {@code ALL_QUEUE_TABLES}, {@code ALL_CONTEXT},
 * and table filters such as {@code IOT_TYPE}/{@code SECONDARY}). The thin
 * TrixDB schema/table adapters use TrixDB's visible dictionaries and exact
 * name matching instead.</p>
 */
final class TrixFlywayDatabase extends Database<TrixFlywayConnection> {
    static final String LOCK_TABLE = "TRIXDB_FLYWAY_LOCK";

    private final boolean oracleDialect;

    TrixFlywayDatabase(
            Configuration configuration,
            JdbcConnectionFactory jdbcConnectionFactory,
            StatementInterceptor statementInterceptor) {
        super(configuration, jdbcConnectionFactory, statementInterceptor);
        TrixDialectContext.TrixDialect dialect = TrixDialectContext.fromConnection(rawMainJdbcConnection);
        if (dialect == null) {
            dialect = TrixDialectContext.resolve(configuration);
        }
        this.oracleDialect = dialect.isOracle();
        TrixDialectContext.remember(configuration, dialect);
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
        // TrixDB's reported product version (0.1.x) is its embedded engine
        // version, not a vendor server version; vendor minimum-version gates
        // do not apply.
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
    protected String getOpenQuote() {
        return oracleDialect ? "\"" : "`";
    }

    @Override
    protected String getCloseQuote() {
        return oracleDialect ? "\"" : "`";
    }

    @Override
    protected String getEscapedQuote() {
        return oracleDialect ? "\"\"" : "``";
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
    public boolean supportsEmptyMigrationDescription() {
        // Oracle converts '' to NULL and flyway's description column is NOT NULL.
        return !oracleDialect;
    }

    @Override
    public String getRawCreateScript(Table table, boolean baseline) {
        String tablespace = configuration.getTablespace() == null
                ? ""
                : " TABLESPACE " + quote(configuration.getTablespace());
        if (oracleDialect) {
            return "CREATE TABLE " + table + " (\n"
                    + "    \"installed_rank\" INT NOT NULL,\n"
                    + "    \"version\" VARCHAR2(50),\n"
                    + "    \"description\" VARCHAR2(200) NOT NULL,\n"
                    + "    \"type\" VARCHAR2(20) NOT NULL,\n"
                    + "    \"script\" VARCHAR2(1000) NOT NULL,\n"
                    + "    \"checksum\" INT,\n"
                    + "    \"installed_by\" VARCHAR2(100) NOT NULL,\n"
                    + "    \"installed_on\" TIMESTAMP DEFAULT CURRENT_TIMESTAMP NOT NULL,\n"
                    + "    \"execution_time\" INT NOT NULL,\n"
                    + "    \"success\" NUMBER(1) NOT NULL,\n"
                    + "    CONSTRAINT " + quote(table.getName() + "_pk") + " PRIMARY KEY (\"installed_rank\")\n"
                    + ")" + tablespace + ";\n"
                    + (baseline ? getBaselineStatement(table) + ";\n" : "")
                    + "CREATE INDEX " + quote(table.getSchema().getName(), table.getName() + "_s_idx")
                    + " ON " + table + " (\"success\");\n";
        }
        // MySQL profile: keep Flyway's standard history shape; TrixDB's
        // parser accepts ENGINE=InnoDB and the secondary index statement.
        String baselineMarker = baseline ? ";\n" + getBaselineStatement(table) : "";
        return "CREATE TABLE " + table + " (\n"
                + "    `installed_rank` INT NOT NULL,\n"
                + "    `version` VARCHAR(50),\n"
                + "    `description` VARCHAR(200) NOT NULL,\n"
                + "    `type` VARCHAR(20) NOT NULL,\n"
                + "    `script` VARCHAR(1000) NOT NULL,\n"
                + "    `checksum` INT,\n"
                + "    `installed_by` VARCHAR(100) NOT NULL,\n"
                + "    `installed_on` TIMESTAMP NOT NULL DEFAULT NOW(),\n"
                + "    `execution_time` INT NOT NULL,\n"
                + "    `success` BOOL NOT NULL,\n"
                + "    CONSTRAINT " + quote(table.getName() + "_pk") + " PRIMARY KEY (`installed_rank`)\n"
                + ")" + tablespace + " ENGINE=InnoDB" + baselineMarker + ";\n"
                + "CREATE INDEX " + quote(table.getName() + "_s_idx") + " ON " + table + " (`success`);";
    }

    Connection openLockConnection() {
        try {
            return jdbcConnectionFactory.openConnection();
        } catch (RuntimeException e) {
            throw e;
        } catch (Exception e) {
            throw new org.flywaydb.core.api.FlywayException(
                    "Unable to open a TrixDB migration lock connection", e);
        }
    }
}

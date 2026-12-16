package io.trixdb.flyway;

import org.flywaydb.core.internal.database.base.Schema;
import org.flywaydb.core.internal.jdbc.JdbcTemplate;

import java.sql.ResultSet;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.List;

final class TrixFlywaySchema extends Schema<TrixFlywayDatabase, TrixFlywayTable> {
    TrixFlywaySchema(JdbcTemplate jdbcTemplate, TrixFlywayDatabase database, String name) {
        super(jdbcTemplate, database, name);
    }

    @Override
    protected boolean doExists() throws SQLException {
        return true;
    }

    @Override
    protected boolean doEmpty() throws SQLException {
        return doAllTables().length == 0;
    }

    @Override
    protected void doCreate() throws SQLException {
        // Default schema exists in TrixDB
    }

    @Override
    protected void doDrop() throws SQLException {
        doClean();
    }

    @Override
    protected void doClean() throws SQLException {
        for (TrixFlywayTable table : doAllTables()) {
            table.drop();
        }
    }

    @Override
    protected TrixFlywayTable[] doAllTables() throws SQLException {
        List<TrixFlywayTable> tables = new ArrayList<>();
        try (ResultSet rs = jdbcTemplate.getConnection().getMetaData()
                .getTables(null, name, "%", new String[]{"TABLE"})) {
            while (rs.next()) {
                String tableName = rs.getString("TABLE_NAME");
                if (tableName != null) {
                    tables.add(new TrixFlywayTable(jdbcTemplate, database, this, tableName));
                }
            }
        }
        return tables.toArray(new TrixFlywayTable[0]);
    }

    @Override
    public TrixFlywayTable getTable(String tableName) {
        return new TrixFlywayTable(jdbcTemplate, database, this, tableName);
    }
}

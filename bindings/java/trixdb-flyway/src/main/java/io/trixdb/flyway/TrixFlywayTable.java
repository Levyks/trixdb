package io.trixdb.flyway;

import org.flywaydb.core.internal.database.base.Table;
import org.flywaydb.core.internal.jdbc.JdbcTemplate;

import java.sql.ResultSet;
import java.sql.SQLException;

final class TrixFlywayTable extends Table<TrixFlywayDatabase, TrixFlywaySchema> {
    TrixFlywayTable(
            JdbcTemplate jdbcTemplate,
            TrixFlywayDatabase database,
            TrixFlywaySchema schema,
            String name) {
        super(jdbcTemplate, database, schema, name);
    }

    @Override
    protected void doDrop() throws SQLException {
        jdbcTemplate.execute("DROP TABLE " + this);
    }

    @Override
    protected boolean doExists() throws SQLException {
        try (ResultSet rs = jdbcTemplate.getConnection().getMetaData()
                .getTables(null, schema.getName(), name, new String[]{"TABLE"})) {
            return rs.next();
        }
    }

    @Override
    protected void doLock() throws SQLException {
        // Acquire a lightweight read/lock probe on the history table
        jdbcTemplate.execute("SELECT " + database.quote("installed_rank") + " FROM " + this + " FOR UPDATE");
    }
}

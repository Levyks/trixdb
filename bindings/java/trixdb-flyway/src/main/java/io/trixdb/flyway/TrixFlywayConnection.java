package io.trixdb.flyway;

import org.flywaydb.core.internal.database.base.Connection;
import org.flywaydb.core.internal.database.base.Schema;

import java.sql.SQLException;

final class TrixFlywayConnection extends Connection<TrixFlywayDatabase> {
    TrixFlywayConnection(TrixFlywayDatabase database, java.sql.Connection connection) {
        super(database, connection);
    }

    @Override
    protected String getCurrentSchemaNameOrSearchPath() throws SQLException {
        String schema = getJdbcConnection().getSchema();
        return schema != null ? schema : "DEFAULT";
    }

    @Override
    public void doChangeCurrentSchemaOrSearchPathTo(String schema) throws SQLException {
        if (schema != null && !schema.isBlank()) {
            getJdbcConnection().setSchema(schema);
        }
    }

    @Override
    public Schema<TrixFlywayDatabase, TrixFlywayTable> getSchema(String name) {
        return new TrixFlywaySchema(jdbcTemplate, database, name);
    }
}

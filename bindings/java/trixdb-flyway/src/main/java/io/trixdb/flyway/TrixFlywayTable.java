package io.trixdb.flyway;

import java.sql.ResultSet;
import java.sql.SQLException;
import org.flywaydb.core.internal.database.base.Table;
import org.flywaydb.core.internal.jdbc.JdbcTemplate;

/**
 * TrixDB table adapter. Existence checks use exact schema/table matching from
 * metadata rows, so names containing {@code _} or {@code %} are not treated as
 * patterns and lookalike tables cannot satisfy the check.
 */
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
        // TrixDB rejects Oracle's CASCADE CONSTRAINTS PURGE suffix; plain DROP
        // TABLE is the engine's supported form.
        jdbcTemplate.execute("DROP TABLE " + database.quote(schema.getName(), name));
    }

    @Override
    protected boolean doExists() throws SQLException {
        try (ResultSet rs = jdbcTemplate.getConnection().getMetaData()
                .getTables(null, null, "%", new String[]{"TABLE"})) {
            while (rs.next()) {
                if (name.equalsIgnoreCase(rs.getString("TABLE_NAME"))
                        && schema.getName().equalsIgnoreCase(rs.getString("TABLE_SCHEM"))) {
                    return true;
                }
            }
            return false;
        }
    }

    @Override
    protected void doLock() {
        // Flyway table locks are acquired by TrixFlywayConnection.lock using
        // the dedicated lock row transaction, which survives implicit DDL
        // commits on the migration connection.
    }

    @Override
    protected void doUnlock() {
        // Released with the lock-connection transaction.
    }
}

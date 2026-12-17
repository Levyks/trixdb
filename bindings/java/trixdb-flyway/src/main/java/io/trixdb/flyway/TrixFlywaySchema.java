package io.trixdb.flyway;

import java.sql.ResultSet;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import org.flywaydb.core.api.FlywayException;
import org.flywaydb.core.internal.database.base.Schema;
import org.flywaydb.core.internal.database.base.Table;
import org.flywaydb.core.internal.jdbc.JdbcTemplate;
import org.flywaydb.core.internal.util.StringUtils;

/**
 * TrixDB schema adapter. Uses TrixDB's visible dictionaries and exact
 * identifier matching rather than pattern queries or vendor dictionary views
 * that TrixDB does not implement.
 */
final class TrixFlywaySchema extends Schema<TrixFlywayDatabase, TrixFlywayTable> {
    TrixFlywaySchema(JdbcTemplate jdbcTemplate, TrixFlywayDatabase database, String name) {
        super(jdbcTemplate, database, name);
    }

    private boolean sameName(String candidate) {
        return candidate != null && candidate.equalsIgnoreCase(name);
    }

    @Override
    protected boolean doExists() throws SQLException {
        try (ResultSet rs = jdbcTemplate.getConnection().getMetaData().getSchemas()) {
            while (rs.next()) {
                if (sameName(rs.getString("TABLE_SCHEM"))) {
                    return true;
                }
            }
        }
        return false;
    }

    @Override
    protected boolean doEmpty() throws SQLException {
        if (database.isOracleDialect()) {
            List<String> owners = jdbcTemplate.queryForStringList(
                    "SELECT OWNER FROM ALL_OBJECTS");
            for (String owner : owners) {
                if (sameName(owner)) {
                    return false;
                }
            }
            return true;
        }
        try (ResultSet rs = jdbcTemplate.getConnection().getMetaData()
                .getTables(null, null, "%", null)) {
            while (rs.next()) {
                if (sameName(rs.getString("TABLE_SCHEM"))) {
                    return false;
                }
            }
        }
        return true;
    }

    @Override
    protected void doCreate() throws SQLException {
        if (database.isOracleDialect()) {
            String user = name.toUpperCase(Locale.ROOT);
            boolean created = false;
            try {
                jdbcTemplate.execute(
                        "CREATE USER " + user + " IDENTIFIED BY \"FFllyywwaayy00!!\"");
                created = true;
                jdbcTemplate.execute("GRANT CREATE SESSION TO " + user);
                jdbcTemplate.execute("GRANT RESOURCE TO " + user);
            } catch (SQLException | RuntimeException e) {
                if (created) {
                    try {
                        jdbcTemplate.execute("DROP USER " + user + " CASCADE");
                    } catch (SQLException ignored) {
                        // Preserve the original creation failure.
                    }
                }
                throw e;
            }
            return;
        }
        jdbcTemplate.execute("CREATE SCHEMA " + database.quote(name));
    }

    @Override
    protected void doDrop() throws SQLException {
        if (database.isOracleDialect()) {
            String current = jdbcTemplate.getConnection().getSchema();
            if (sameName(current)) {
                throw new FlywayException(
                        "Refusing to drop the current TrixDB Oracle schema " + database.quote(name));
            }
            jdbcTemplate.execute(
                    "DROP USER " + name.toUpperCase(Locale.ROOT) + " CASCADE");
            return;
        }
        jdbcTemplate.execute("DROP SCHEMA " + database.quote(name));
    }

    @Override
    protected void doClean() throws SQLException {
        if (database.isOracleDialect()) {
            String current = jdbcTemplate.getConnection().getSchema();
            if (sameName(current) && !"DEFAULT".equalsIgnoreCase(name)) {
                // Current user schema is still cleanable in TrixDB: it owns the
                // objects and the user itself is not dropped by clean.
            }
        }
        List<String> views = objectNames("VIEW");
        for (String view : views) {
            jdbcTemplate.execute("DROP VIEW " + database.quote(name, view));
        }
        List<String> tables = objectNames("TABLE");
        for (String table : dropOrder(tables)) {
            jdbcTemplate.execute("DROP TABLE " + database.quote(name, table));
        }
        if (database.isOracleDialect()) {
            List<String> sequences = new ArrayList<>();
            try (ResultSet rs = jdbcTemplate.getConnection()
                    .prepareStatement("SELECT SEQUENCE_OWNER, SEQUENCE_NAME FROM ALL_SEQUENCES")
                    .executeQuery()) {
                while (rs.next()) {
                    if (sameName(rs.getString(1))) {
                        String sequence = rs.getString(2);
                        if (sequence != null && !sequence.toUpperCase(Locale.ROOT).startsWith("ISEQ$$_")) {
                            sequences.add(sequence);
                        }
                    }
                }
            }
            for (String sequence : sequences) {
                jdbcTemplate.execute("DROP SEQUENCE " + database.quote(name, sequence));
            }
        }
    }

    private List<String> objectNames(String tableType) throws SQLException {
        List<String> result = new ArrayList<>();
        try (ResultSet rs = jdbcTemplate.getConnection().getMetaData()
                .getTables(null, null, "%", new String[]{tableType})) {
            while (rs.next()) {
                if (sameName(rs.getString("TABLE_SCHEM"))) {
                    String tableName = rs.getString("TABLE_NAME");
                    if (tableName != null) {
                        result.add(tableName);
                    }
                }
            }
        }
        return result;
    }

    /**
     * Orders tables so referencing children are dropped before their parents
     * (TrixDB rejects dropping a referenced parent table).
     */
    private List<String> dropOrder(List<String> tables) throws SQLException {
        Map<String, Set<String>> dependencies = new HashMap<>();
        for (String table : tables) {
            Set<String> parents = new LinkedHashSet<>();
            try (ResultSet rs = jdbcTemplate.getConnection().getMetaData()
                    .getImportedKeys(null, null, table)) {
                while (rs.next()) {
                    if (sameName(rs.getString("FKTABLE_SCHEM"))) {
                        String parent = rs.getString("PKTABLE_NAME");
                        if (parent != null && !parent.equalsIgnoreCase(table)) {
                            parents.add(parent);
                        }
                    }
                }
            }
            dependencies.put(table, parents);
        }
        List<String> ordered = new ArrayList<>();
        Set<String> visiting = new HashSet<>();
        Set<String> visited = new HashSet<>();
        for (String table : tables) {
            visit(table, dependencies, visiting, visited, ordered);
        }
        return ordered;
    }

    private void visit(
            String table,
            Map<String, Set<String>> dependencies,
            Set<String> visiting,
            Set<String> visited,
            List<String> ordered) {
        if (visited.contains(table)) {
            return;
        }
        if (!visiting.add(table)) {
            return;
        }
        Set<String> parents = dependencies.get(table);
        if (parents != null) {
            for (String parent : parents) {
                String match = findTableName(dependencies.keySet(), parent);
                if (match != null) {
                    visit(match, dependencies, visiting, visited, ordered);
                }
            }
        }
        visiting.remove(table);
        visited.add(table);
        ordered.add(table);
    }

    private static String findTableName(Set<String> names, String target) {
        for (String name : names) {
            if (name.equalsIgnoreCase(target)) {
                return name;
            }
        }
        return null;
    }

    @Override
    protected TrixFlywayTable[] doAllTables() throws SQLException {
        List<String> names = objectNames("TABLE");
        TrixFlywayTable[] tables = new TrixFlywayTable[names.size()];
        for (int i = 0; i < names.size(); i++) {
            tables[i] = new TrixFlywayTable(jdbcTemplate, database, this, names.get(i));
        }
        return tables;
    }

    @Override
    public TrixFlywayTable getTable(String tableName) {
        return new TrixFlywayTable(jdbcTemplate, database, this, tableName);
    }
}

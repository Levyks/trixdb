package io.trixdb.jdbc;

import io.trixdb.nativeffi.SqlDialect;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.EnumSource;

import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.Statement;
import java.sql.Types;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.UUID;

import static org.junit.jupiter.api.Assertions.*;

/**
 * Metadata integrity regression suite: composite primary keys, foreign keys,
 * indexes, views, pattern escaping, non-default schemas, principals/grants,
 * honest capability claims, and failure propagation.
 */
class B2MetadataTest {

    @AfterEach
    void cleanup() {
        TrixDatabaseRegistry.defaultRegistry().closeAll();
    }

    private static String dialectText(SqlDialect d) {
        return d == SqlDialect.ORACLE ? "oracle" : "mysql";
    }

    private static String newUrl(SqlDialect d) {
        return "jdbc:trixdb:mem:meta-" + d + "-" + UUID.randomUUID()
                + "?dialect=" + dialectText(d) + "&keepAlive=true";
    }

    private static String num(SqlDialect d) {
        return d == SqlDialect.ORACLE ? "NUMBER" : "BIGINT";
    }

    private static String dec(SqlDialect d) {
        return d == SqlDialect.ORACLE ? "NUMBER(10,2)" : "DECIMAL(10,2)";
    }

    private static String vc(SqlDialect d, int n) {
        return d == SqlDialect.ORACLE ? "VARCHAR2(" + n + ")" : "VARCHAR(" + n + ")";
    }

    private static String q(DialectInfo info, String identifier) {
        return info.quote + identifier.replace(info.quote, info.quote + info.quote) + info.quote;
    }

    private record DialectInfo(SqlDialect dialect, String quote) {}

    private static DialectInfo info(SqlDialect d) {
        return new DialectInfo(d, d == SqlDialect.ORACLE ? "\"" : "`");
    }

    private static List<Map<String, String>> readRows(ResultSet rs) throws Exception {
        List<Map<String, String>> rows = new ArrayList<>();
        try (rs) {
            ResultSetMetaData md = rs.getMetaData();
            while (rs.next()) {
                Map<String, String> row = new LinkedHashMap<>();
                for (int i = 1; i <= md.getColumnCount(); i++) {
                    row.put(md.getColumnLabel(i), rs.getString(i));
                }
                rows.add(row);
            }
        }
        return rows;
    }

    private static List<String> columnNames(ResultSet rs) throws Exception {
        List<String> names = new ArrayList<>();
        try (rs) {
            ResultSetMetaData md = rs.getMetaData();
            for (int i = 1; i <= md.getColumnCount(); i++) {
                names.add(md.getColumnLabel(i));
            }
        }
        return names;
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void tablesColumnsCompositeKeyForeignKeyAndIndexes(SqlDialect dialect) throws Exception {
        String url = newUrl(dialect);
        try (Connection conn = DriverManager.getConnection(url);
             Statement st = conn.createStatement()) {
            st.execute("CREATE TABLE meta_parent (pa " + num(dialect) + ", pb " + num(dialect)
                    + ", note " + vc(dialect, 30) + " DEFAULT 'd', "
                    + "CONSTRAINT pk_meta_parent PRIMARY KEY (pa, pb))");
            st.execute("CREATE TABLE meta_child (id " + num(dialect) + " PRIMARY KEY, pa "
                    + num(dialect) + ", pb " + num(dialect) + ", amount " + dec(dialect)
                    + ", CONSTRAINT fk_meta_child FOREIGN KEY (pa, pb) REFERENCES meta_parent (pa, pb))");
            st.execute("CREATE INDEX idx_meta_parent_note ON meta_parent (note)");
            st.execute("CREATE VIEW meta_view AS SELECT pa, note FROM meta_parent");

            DatabaseMetaData md = conn.getMetaData();
            String expectedSchema = dialect == SqlDialect.ORACLE ? "DEFAULT" : "default";

            // getTables: both tables and the view, exact column shape, profile fields.
            List<Map<String, String>> tables = readRows(
                    md.getTables(null, null, "meta_%", null));
            assertEquals(3, tables.size());
            assertEquals(List.of("meta_child", "meta_parent"), tables.stream()
                    .filter(r -> "TABLE".equals(r.get("TABLE_TYPE")))
                    .map(r -> r.get("TABLE_NAME").toLowerCase()).sorted().toList());
            assertTrue(tables.stream().anyMatch(r -> "meta_view".equalsIgnoreCase(r.get("TABLE_NAME"))
                    && "VIEW".equals(r.get("TABLE_TYPE"))));

            Map<String, String> parentRow = tables.stream()
                    .filter(r -> "meta_parent".equalsIgnoreCase(r.get("TABLE_NAME")))
                    .findFirst().orElseThrow();
            assertEquals(expectedSchema, parentRow.get("TABLE_SCHEM"));
            if (dialect == SqlDialect.ORACLE) {
                assertNull(parentRow.get("TABLE_CAT"));
            } else {
                assertEquals(expectedSchema, parentRow.get("TABLE_CAT"));
            }

            // Type filter and pattern escape.
            List<Map<String, String>> onlyViews = readRows(
                    md.getTables(null, null, "meta_%", new String[]{"VIEW"}));
            assertEquals(1, onlyViews.size());
            assertEquals("meta_view", onlyViews.get(0).get("TABLE_NAME").toLowerCase());

            // Catalog/schema filters are enforced consistently.
            assertTrue(readRows(md.getTables("bogus_catalog", null, "%", null)).isEmpty());
            assertTrue(readRows(md.getTables(null, "no_such_schema", "%", null)).isEmpty());
            assertEquals(2, readRows(md.getTables(null, expectedSchema, "meta_%",
                    new String[]{"TABLE"})).size());
            if (dialect == SqlDialect.MY_SQL) {
                assertEquals(3, readRows(md.getTables("default", null, "meta_%", null)).size());
            }

            // getColumns
            List<Map<String, String>> columns = readRows(
                    md.getColumns(null, null, "meta_parent", "%"));
            assertEquals(3, columns.size());
            assertEquals(List.of("PA", "PB", "NOTE"),
                    columns.stream().map(r -> r.get("COLUMN_NAME").toUpperCase()).toList());
            assertEquals("1", columns.get(0).get("ORDINAL_POSITION"));
            assertEquals("NO", columns.get(0).get("IS_NULLABLE"));
            assertEquals("YES", columns.get(2).get("IS_NULLABLE"));
            assertEquals("NO", columns.get(0).get("IS_AUTOINCREMENT"));
            Long noteType = Long.parseLong(columns.get(2).get("DATA_TYPE"));
            assertEquals(Types.VARCHAR, noteType.intValue());
            assertNotNull(columns.get(2).get("COLUMN_DEF"), "explicit default must be reported");
            assertTrue(columns.get(2).get("COLUMN_DEF").toLowerCase().contains("d"));

            // Composite primary key order.
            List<Map<String, String>> pk = readRows(md.getPrimaryKeys(null, null, "meta_parent"));
            assertEquals(2, pk.size());
            assertEquals("PA", pk.get(0).get("COLUMN_NAME").toUpperCase());
            assertEquals("1", pk.get(0).get("KEY_SEQ"));
            assertEquals("PB", pk.get(1).get("COLUMN_NAME").toUpperCase());
            assertEquals("2", pk.get(1).get("KEY_SEQ"));
            assertNotNull(pk.get(0).get("PK_NAME"));

            // Indexes: primary unique and secondary non-unique, both present.
            List<Map<String, String>> indexes = readRows(
                    md.getIndexInfo(null, null, "meta_parent", false, false));
            assertTrue(indexes.stream().anyMatch(r -> "idx_meta_parent_note".equalsIgnoreCase(
                    r.get("INDEX_NAME")) && "true".equals(r.get("NON_UNIQUE"))
                    && "NOTE".equalsIgnoreCase(r.get("COLUMN_NAME"))));
            assertTrue(indexes.stream().anyMatch(r -> "false".equals(r.get("NON_UNIQUE"))));
            List<Map<String, String>> uniqueIndexes = readRows(
                    md.getIndexInfo(null, null, "meta_parent", true, false));
            assertTrue(uniqueIndexes.stream().allMatch(r -> "false".equals(r.get("NON_UNIQUE"))));
            assertTrue(readRows(md.getIndexInfo(null, null, "meta_child", false, false)).size() >= 1);

            // Foreign keys from both directions and cross reference.
            List<Map<String, String>> imported = readRows(
                    md.getImportedKeys(null, null, "meta_child"));
            assertEquals(2, imported.size());
            assertEquals("META_PARENT", imported.get(0).get("PKTABLE_NAME").toUpperCase());
            assertEquals("META_CHILD", imported.get(0).get("FKTABLE_NAME").toUpperCase());
            assertEquals("PA", imported.get(0).get("PKCOLUMN_NAME").toUpperCase());
            assertEquals("PA", imported.get(0).get("FKCOLUMN_NAME").toUpperCase());
            assertEquals("1", imported.get(0).get("KEY_SEQ"));
            assertEquals("PB", imported.get(1).get("PKCOLUMN_NAME").toUpperCase());
            assertEquals("2", imported.get(1).get("KEY_SEQ"));
            assertEquals("FK_META_CHILD", imported.get(0).get("FK_NAME").toUpperCase());

            List<Map<String, String>> exported = readRows(
                    md.getExportedKeys(null, null, "meta_parent"));
            assertEquals(2, exported.size());
            List<Map<String, String>> cross = readRows(md.getCrossReference(
                    null, null, "meta_parent", null, null, "meta_child"));
            assertEquals(2, cross.size());
            assertTrue(readRows(md.getCrossReference(
                    null, null, "meta_child", null, null, "meta_parent")).isEmpty());

            // Query failures must not be swallowed: closed connection propagates.
            conn.close();
            assertThrows(SQLException.class, () -> md.getPrimaryKeys(null, null, "meta_parent"));
            assertThrows(SQLException.class, () -> md.getTables(null, null, "%", null));
        }
    }

    @Test
    void mysqlForeignKeysReportReferencedIndexAndActions() throws Exception {
        try (Connection conn = DriverManager.getConnection(newUrl(SqlDialect.MY_SQL));
             Statement st = conn.createStatement()) {
            st.execute("CREATE TABLE fk_parent (id BIGINT PRIMARY KEY, a BIGINT, b BIGINT, "
                    + "CONSTRAINT uq_parent_ab UNIQUE (a, b))");
            st.execute("CREATE TABLE fk_child (id BIGINT PRIMARY KEY, x BIGINT, y BIGINT, "
                    + "p BIGINT, CONSTRAINT fk_pair FOREIGN KEY (x, y) REFERENCES fk_parent (a, b) "
                    + "ON UPDATE CASCADE ON DELETE SET NULL, "
                    + "CONSTRAINT fk_single FOREIGN KEY (p) REFERENCES fk_parent (id) ON DELETE CASCADE)");

            DatabaseMetaData md = conn.getMetaData();
            assertTrue(readRows(md.getTableTypes()).stream()
                    .anyMatch(r -> "SYSTEM VIEW".equals(r.get("TABLE_TYPE"))));
            assertEquals(1, readRows(md.getTables(null, "information_schema", "CHECK_CONSTRAINTS",
                    new String[]{"SYSTEM VIEW"})).size());
            List<Map<String, String>> imported = readRows(md.getImportedKeys("default", null, "fk_child"));
            assertEquals(3, imported.size());
            List<Map<String, String>> pair = imported.stream()
                    .filter(r -> "fk_pair".equalsIgnoreCase(r.get("FK_NAME"))).toList();
            assertEquals(2, pair.size());
            assertEquals(List.of("1", "2"), pair.stream().map(r -> r.get("KEY_SEQ")).toList());
            assertEquals(List.of("a", "b"), pair.stream()
                    .map(r -> r.get("PKCOLUMN_NAME").toLowerCase()).toList());
            for (Map<String, String> row : pair) {
                assertEquals("uq_parent_ab", row.get("PK_NAME").toLowerCase());
                assertEquals(Integer.toString(DatabaseMetaData.importedKeyCascade), row.get("UPDATE_RULE"));
                assertEquals(Integer.toString(DatabaseMetaData.importedKeySetNull), row.get("DELETE_RULE"));
            }
            Map<String, String> single = imported.stream()
                    .filter(r -> "fk_single".equalsIgnoreCase(r.get("FK_NAME"))).findFirst().orElseThrow();
            assertEquals("PRIMARY", single.get("PK_NAME").toUpperCase());
            assertEquals(Integer.toString(DatabaseMetaData.importedKeyCascade), single.get("DELETE_RULE"));
            assertEquals(3, readRows(md.getExportedKeys("default", null, "fk_parent")).size());
            assertEquals(3, readRows(md.getCrossReference(
                    "default", null, "fk_parent", "default", null, "fk_child")).size());
            assertTrue(readRows(md.getExportedKeys("missing", null, "fk_parent")).isEmpty());
            assertTrue(readRows(md.getImportedKeys("missing", null, "fk_child")).isEmpty());
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void patternEscapesQuotedAndLiteralWildcardNames(SqlDialect dialect) throws Exception {
        DialectInfo qi = info(dialect);
        try (Connection conn = DriverManager.getConnection(newUrl(dialect));
             Statement st = conn.createStatement()) {
            for (String name : new String[]{"a_b", "azb", "a%b", "Mixed_Case"}) {
                st.execute("CREATE TABLE " + q(qi, name) + " (id " + num(dialect) + " PRIMARY KEY)");
            }
            DatabaseMetaData md = conn.getMetaData();
            String escape = md.getSearchStringEscape();
            assertEquals("\\", escape);

            List<String> literalUnder = readRows(
                    md.getTables(null, null, "a" + escape + "_b", new String[]{"TABLE"}))
                    .stream().map(r -> r.get("TABLE_NAME")).toList();
            assertEquals(List.of("a_b"), literalUnder);

            List<String> literalPercent = readRows(
                    md.getTables(null, null, "a" + escape + "%b", new String[]{"TABLE"}))
                    .stream().map(r -> r.get("TABLE_NAME")).toList();
            assertEquals(List.of("a%b"), literalPercent);

            List<String> underscoreWild = readRows(
                    md.getTables(null, null, "a_b", new String[]{"TABLE"}))
                    .stream().map(r -> r.get("TABLE_NAME")).sorted().toList();
            assertEquals(List.of("a%b", "a_b", "azb"), underscoreWild);

            List<String> columns = readRows(
                    md.getColumns(null, null, "Mixed" + escape + "_Case", "ID"))
                    .stream().map(r -> r.get("TABLE_NAME")).toList();
            assertEquals(List.of("Mixed_Case"), columns);
        }
    }

    @Test
    void nonDefaultSchemaAndCatalogFilteringMysql() throws Exception {
        try (Connection conn = DriverManager.getConnection(newUrl(SqlDialect.MY_SQL));
             Statement st = conn.createStatement()) {
            st.execute("CREATE SCHEMA meta_other");
            st.execute("USE `meta_other`");
            st.execute("CREATE TABLE other_table (id BIGINT PRIMARY KEY)");
            DatabaseMetaData md = conn.getMetaData();
            List<Map<String, String>> schemas = readRows(md.getSchemas(null, "meta%"));
            assertTrue(schemas.stream().anyMatch(r -> "meta_other".equals(r.get("TABLE_SCHEM"))));
            List<Map<String, String>> tables = readRows(
                    md.getTables(null, "meta_other", "other%", new String[]{"TABLE"}));
            assertEquals(1, tables.size());
            assertEquals("other_table", tables.get(0).get("TABLE_NAME"));
            assertEquals("meta_other", tables.get(0).get("TABLE_SCHEM"));
            assertTrue(readRows(md.getTables(null, "default", "other%", null)).isEmpty());
            List<Map<String, String>> cols = readRows(
                    md.getColumns(null, "meta_other", "other_table", "%"));
            assertEquals(1, cols.size());
            assertEquals("id", cols.get(0).get("COLUMN_NAME"));
            // Injection through setSchema is quoted safely and leaves tables intact.
            assertThrows(SQLException.class,
                    () -> conn.setSchema("x`; DROP TABLE `meta_other`.`other_table`; --"));
            assertTrue(md.getTables(null, "meta_other", "other%", null).next());
        }
    }

    @Test
    void metadataPrivilegesAndRevocationOracle() throws Exception {
        String dbName = "meta-grants-" + UUID.randomUUID();
        String adminUrl = "jdbc:trixdb:mem:" + dbName + "?dialect=oracle&keepAlive=true";
        String readerUrl = "jdbc:trixdb:mem:" + dbName
                + "?dialect=oracle&user=META_READER&password=readerpw";
        try (Connection admin = DriverManager.getConnection(adminUrl);
             Statement st = admin.createStatement()) {
            st.execute("CREATE TABLE granted_items (id NUMBER PRIMARY KEY, label VARCHAR2(20))");
            st.execute("CREATE TABLE secret_items (id NUMBER PRIMARY KEY, secret VARCHAR2(20))");
            st.execute("CREATE INDEX idx_granted_label ON granted_items (label)");
            st.execute("CREATE USER meta_reader IDENTIFIED BY readerpw");
            st.execute("GRANT CREATE SESSION TO meta_reader");

            // Before grant the reader sees neither table.
            try (Connection reader = DriverManager.getConnection(readerUrl)) {
                DatabaseMetaData rmd = reader.getMetaData();
                List<String> before = readRows(rmd.getTables(null, null, "%", new String[]{"TABLE"}))
                        .stream().map(r -> r.get("TABLE_NAME").toUpperCase()).toList();
                assertFalse(before.contains("GRANTED_ITEMS"));
                assertFalse(before.contains("SECRET_ITEMS"));
                assertTrue(readRows(rmd.getPrimaryKeys(null, null, "granted_items")).isEmpty());
                assertTrue(readRows(rmd.getIndexInfo(null, null, "granted_items", false, false)).isEmpty());
            }

            st.execute("GRANT SELECT ON granted_items TO meta_reader");

            try (Connection reader = DriverManager.getConnection(readerUrl)) {
                DatabaseMetaData rmd = reader.getMetaData();
                List<String> afterGrant = readRows(rmd.getTables(null, null, "%", new String[]{"TABLE"}))
                        .stream().map(r -> r.get("TABLE_NAME").toUpperCase()).toList();
                assertTrue(afterGrant.contains("GRANTED_ITEMS"), afterGrant.toString());
                assertFalse(afterGrant.contains("SECRET_ITEMS"), afterGrant.toString());
                assertEquals(2, readRows(rmd.getColumns(null, null, "granted_items", "%")).size());
                assertEquals(1, readRows(rmd.getPrimaryKeys(null, null, "granted_items")).size());
                assertTrue(readRows(rmd.getIndexInfo(null, null, "granted_items", false, false))
                        .stream().anyMatch(r -> "IDX_GRANTED_LABEL".equalsIgnoreCase(r.get("INDEX_NAME"))));
                assertTrue(readRows(rmd.getTablePrivileges(null, null, "granted_items"))
                        .stream().anyMatch(r -> "META_READER".equalsIgnoreCase(r.get("GRANTEE"))
                                && "SELECT".equalsIgnoreCase(r.get("PRIVILEGE"))));
            }

            st.execute("REVOKE SELECT ON granted_items FROM meta_reader");
            try (Connection reader = DriverManager.getConnection(readerUrl)) {
                DatabaseMetaData rmd = reader.getMetaData();
                List<String> afterRevoke = readRows(rmd.getTables(null, null, "%", new String[]{"TABLE"}))
                        .stream().map(r -> r.get("TABLE_NAME").toUpperCase()).toList();
                assertFalse(afterRevoke.contains("GRANTED_ITEMS"), afterRevoke.toString());
                assertTrue(readRows(rmd.getColumns(null, null, "granted_items", "%")).isEmpty());
                assertTrue(readRows(rmd.getPrimaryKeys(null, null, "granted_items")).isEmpty());
                assertTrue(readRows(rmd.getIndexInfo(null, null, "granted_items", false, false)).isEmpty());
            }
        }
    }

    @Test
    void capabilityClaimsAndEmptyMetadataShapesAreHonest() throws Exception {
        for (SqlDialect dialect : SqlDialect.values()) {
            try (Connection conn = DriverManager.getConnection(newUrl(dialect))) {
                DatabaseMetaData md = conn.getMetaData();
                assertFalse(md.supportsStoredProcedures());
                assertFalse(md.allProceduresAreCallable());
                assertFalse(md.supportsNamedParameters());
                assertTrue(md.supportsBatchUpdates());
                assertTrue(md.supportsGetGeneratedKeys());
                assertFalse(md.supportsStatementPooling());
                assertFalse(md.locatorsUpdateCopy());
                assertThrows(SQLFeatureNotSupportedException.class, () -> conn.prepareCall("{call x()}"));
                assertEquals(List.of("PROCEDURE_CAT", "PROCEDURE_SCHEM", "PROCEDURE_NAME",
                        "RESERVED1", "RESERVED2", "RESERVED3", "REMARKS", "PROCEDURE_TYPE",
                        "SPECIFIC_NAME"), columnNames(md.getProcedures(null, null, "%")));
                assertEquals(20, columnNames(md.getProcedureColumns(null, null, "%", "%")).size());
                assertEquals(6, columnNames(md.getFunctions(null, null, "%")).size());
                assertEquals(17, columnNames(md.getFunctionColumns(null, null, "%", "%")).size());
                assertEquals(4, columnNames(md.getClientInfoProperties()).size());
                assertEquals(7, columnNames(md.getUDTs(null, null, "%", null)).size());
                assertFalse(readRows(md.getTypeInfo()).isEmpty());

                try (Statement st = conn.createStatement()) {
                    st.execute("CREATE TABLE shape_tbl (id " + num(dialect) + " PRIMARY KEY)");
                }
                assertThrows(SQLFeatureNotSupportedException.class,
                        () -> conn.createStatement().setEscapeProcessing(true));
                try (Statement st = conn.createStatement()) {
                    assertThrows(SQLFeatureNotSupportedException.class, () -> st.setMaxFieldSize(10));
                    assertThrows(SQLFeatureNotSupportedException.class, () -> st.setPoolable(true));
                    assertThrows(SQLFeatureNotSupportedException.class,
                            () -> st.setFetchDirection(ResultSet.FETCH_REVERSE));
                    assertThrows(SQLFeatureNotSupportedException.class,
                            () -> conn.setHoldability(ResultSet.CLOSE_CURSORS_AT_COMMIT));
                    assertThrows(SQLFeatureNotSupportedException.class,
                            () -> conn.setNetworkTimeout(Runnable::run, 1000));
                }
                assertTrue(md.getBestRowIdentifier(null, null, "shape_tbl",
                        DatabaseMetaData.bestRowSession, false).next());
            }
        }
    }
}

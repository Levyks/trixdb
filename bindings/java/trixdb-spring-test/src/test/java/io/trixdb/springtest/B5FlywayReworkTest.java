package io.trixdb.springtest;

import io.trixdb.jdbc.TrixDataSource;
import io.trixdb.jdbc.TrixDatabaseRegistry;
import io.trixdb.nativeffi.SqlDialect;
import org.flywaydb.core.Flyway;
import org.flywaydb.core.api.FlywayException;
import org.flywaydb.core.api.output.MigrateResult;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.EnumSource;

import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;

import static org.junit.jupiter.api.Assertions.*;

/**
 * Flyway rework acceptance tests: vendor parser delegation, delimiter and
 * PL/SQL migrations, baseline/repeatable/repair, old-shape history upgrade,
 * schema lifecycle exactness, and concurrent migration exclusion.
 */
class B5FlywayReworkTest {

    @AfterEach
    void cleanup() {
        TrixDatabaseRegistry.defaultRegistry().closeAll();
    }

    private static String dialectName(SqlDialect d) {
        return d == SqlDialect.ORACLE ? "oracle" : "mysql";
    }

    private static String newUrl(SqlDialect d) {
        return "jdbc:trixdb:mem:flyway-" + d + "-" + UUID.randomUUID()
                + "?dialect=" + dialectName(d) + "&keepAlive=true";
    }

    private static String num(SqlDialect d) {
        return d == SqlDialect.ORACLE ? "NUMBER" : "BIGINT";
    }

    private static String vc(SqlDialect d, int len) {
        return d == SqlDialect.ORACLE ? "VARCHAR2(" + len + ")" : "VARCHAR(" + len + ")";
    }

    private static String historyTable(SqlDialect d) {
        return d == SqlDialect.ORACLE ? "\"flyway_schema_history\"" : "flyway_schema_history";
    }

    private static String histCol(SqlDialect d, String name) {
        return d == SqlDialect.ORACLE ? "\"" + name + "\"" : name;
    }

    private static void write(Path dir, String name, String content) throws Exception {
        Files.writeString(dir.resolve(name), content);
    }

    private static int countRows(String url, String sql) throws Exception {
        try (Connection c = DriverManager.getConnection(url);
             Statement st = c.createStatement();
             ResultSet rs = st.executeQuery(sql)) {
            assertTrue(rs.next());
            return rs.getInt(1);
        }
    }

    private static List<String> queryStrings(String url, String sql, int columns) throws Exception {
        List<String> out = new ArrayList<>();
        try (Connection c = DriverManager.getConnection(url);
             Statement st = c.createStatement();
             ResultSet rs = st.executeQuery(sql)) {
            while (rs.next()) {
                StringBuilder row = new StringBuilder();
                for (int i = 1; i <= columns; i++) {
                    if (i > 1) row.append('|');
                    row.append(rs.getString(i));
                }
                out.add(row.toString());
            }
        }
        return out;
    }

    @Test
    void oraclePlsqlMigrationExecutesBlockAndFollowingStatement(@TempDir Path dir) throws Exception {
        write(dir, "V1__plsql.sql", """
                CREATE TABLE plsql_orders (id NUMBER PRIMARY KEY, note VARCHAR2(40));
                DECLARE
                  v_id NUMBER := 7;
                BEGIN
                  -- comment with ; inside
                  INSERT INTO plsql_orders VALUES (v_id, 'from;plsql');
                  INSERT INTO plsql_orders VALUES (v_id + 1, 'second');
                END;
                /
                INSERT INTO plsql_orders VALUES (9, 'after slash');
                """);
        String url = newUrl(SqlDialect.ORACLE);
        try (TrixDataSource ds = new TrixDataSource(url)) {
            Flyway fw = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .load();
            MigrateResult result = fw.migrate();
            assertEquals(1, result.migrationsExecuted);
            fw.validate();
            assertEquals(3, countRows(url, "SELECT COUNT(*) FROM plsql_orders"));
            assertEquals(1, countRows(url, "SELECT COUNT(*) FROM plsql_orders WHERE note = 'from;plsql'"));
            assertEquals(1, countRows(url, "SELECT COUNT(*) FROM plsql_orders WHERE id = 9"));
            assertEquals(0, Flyway.configure().dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath()).load().migrate().migrationsExecuted);
        }
    }

    @Test
    void mysqlDelimiterMigrationExecutesWithFinalEffect(@TempDir Path dir) throws Exception {
        write(dir, "V1__delimiter.sql", """
                CREATE TABLE delim_orders (id BIGINT PRIMARY KEY, note VARCHAR(40));
                DELIMITER $$
                INSERT INTO delim_orders VALUES (1, 'one')$$
                INSERT INTO delim_orders VALUES (2, 'two;still-one-statement')$$
                DELIMITER ;
                INSERT INTO delim_orders VALUES (3, 'after-delimiter');
                """);
        String url = newUrl(SqlDialect.MY_SQL);
        try (TrixDataSource ds = new TrixDataSource(url)) {
            Flyway fw = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .load();
            MigrateResult result = fw.migrate();
            assertEquals(1, result.migrationsExecuted);
            fw.validate();
            assertEquals(3, countRows(url, "SELECT COUNT(*) FROM delim_orders"));
            assertEquals(1, countRows(url,
                    "SELECT COUNT(*) FROM delim_orders WHERE note = 'two;still-one-statement'"));
            assertEquals(1, countRows(url,
                    "SELECT COUNT(*) FROM delim_orders WHERE note = 'after-delimiter'"));
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void baselineRepeatableChecksumChangeAndPartialDdlRepair(
            SqlDialect dialect, @TempDir Path dir) throws Exception {
        String url = newUrl(dialect);
        try (TrixDataSource ds = new TrixDataSource(url);
             Connection admin = DriverManager.getConnection(url);
             Statement st = admin.createStatement()) {
            st.execute("CREATE TABLE legacy_tbl (id " + num(dialect) + " PRIMARY KEY, val "
                    + vc(dialect, 30) + ")");
            st.executeUpdate("INSERT INTO legacy_tbl VALUES (1, 'legacy')");

            write(dir, "V1__init.sql",
                    "CREATE TABLE should_not_run (id " + num(dialect) + " PRIMARY KEY);\n");
            write(dir, "V2__next.sql",
                    "INSERT INTO legacy_tbl VALUES (2, 'v2');\n");

            Flyway fw = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .baselineOnMigrate(true)
                    .baselineVersion("1")
                    .baselineDescription("Base")
                    .load();
            MigrateResult baselineResult = fw.migrate();
            assertEquals(1, baselineResult.migrationsExecuted);
            assertEquals("2", baselineResult.targetSchemaVersion);
            fw.validate();
            assertThrows(java.sql.SQLException.class,
                    () -> countRows(url, "SELECT COUNT(*) FROM should_not_run"),
                    "baseline must skip V1");
            assertEquals(1, countRows(url,
                    "SELECT COUNT(*) FROM legacy_tbl WHERE id = 2 AND val = 'v2'"));
            List<String> historyTypes = queryStrings(url,
                    "SELECT " + histCol(dialect, "type") + " FROM " + historyTable(dialect) + " ORDER BY " + histCol(dialect, "installed_rank"), 1);
            assertTrue(historyTypes.stream().anyMatch(t -> "BASELINE".equalsIgnoreCase(t)),
                    historyTypes.toString());
            assertTrue(historyTypes.stream().anyMatch(t -> "SQL".equalsIgnoreCase(t)),
                    historyTypes.toString());

            // Repeatable migration checksum changes re-run only the repeatable.
            write(dir, "R__seed.sql",
                    "UPDATE legacy_tbl SET val = 'seed-1' WHERE id = 1;\n");
            Flyway fwRepeat = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .load();
            assertEquals(1, fwRepeat.migrate().migrationsExecuted);
            assertEquals("seed-1", queryStrings(url,
                    "SELECT val FROM legacy_tbl WHERE id = 1", 1).get(0));
            write(dir, "R__seed.sql",
                    "UPDATE legacy_tbl SET val = 'seed-2' WHERE id = 1;\n");
            Flyway fwRepeat2 = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .load();
            assertEquals(1, fwRepeat2.migrate().migrationsExecuted);
            assertEquals("seed-2", queryStrings(url,
                    "SELECT val FROM legacy_tbl WHERE id = 1", 1).get(0));
            fwRepeat2.validate();

            // Partial DDL before failure: DDL implicitly commits in TrixDB; Flyway
            // records the failed row and repair removes it after manual cleanup.
            write(dir, "V3__partial.sql",
                    "CREATE TABLE partial_tbl (id " + num(dialect) + " PRIMARY KEY);\n"
                            + "INSERT INTO missing_tbl VALUES (1);\n");
            Flyway fwBroken = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .load();
            assertThrows(FlywayException.class, fwBroken::migrate);
            List<String> failedFlags = queryStrings(url,
                    "SELECT " + histCol(dialect, "success") + " FROM " + historyTable(dialect) + " WHERE " + histCol(dialect, "version") + " = '3'", 1);
            assertEquals(1, failedFlags.size(), failedFlags.toString());
            assertTrue("0".equals(failedFlags.get(0)) || "false".equalsIgnoreCase(failedFlags.get(0)),
                    failedFlags.toString());
            assertEquals(0, countRows(url, "SELECT COUNT(*) FROM partial_tbl WHERE 1 = 0"));
            // The table exists despite the failed migration (implicit DDL commit).
            assertEquals(0, countRows(url, "SELECT COUNT(*) FROM partial_tbl"));
            st.execute("DROP TABLE partial_tbl");

            write(dir, "V3__partial.sql",
                    "CREATE TABLE partial_tbl (id " + num(dialect) + " PRIMARY KEY);\n"
                            + "INSERT INTO partial_tbl VALUES (3);\n");
            Flyway fwFixed = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .load();
            fwFixed.repair();
            MigrateResult repaired = fwFixed.migrate();
            assertEquals(1, repaired.migrationsExecuted);
            assertEquals("3", repaired.targetSchemaVersion);
            fwFixed.validate();
            assertEquals(1, countRows(url, "SELECT COUNT(*) FROM partial_tbl"));
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void oldShapeHistoryTableStillValidatesAndUpgrades(SqlDialect dialect, @TempDir Path dir)
            throws Exception {
        String url = newUrl(dialect);
        try (TrixDataSource ds = new TrixDataSource(url);
             Connection conn = DriverManager.getConnection(url);
             Statement st = conn.createStatement()) {
            write(dir, "V1__init.sql",
                    "CREATE TABLE old_hist_tbl (id " + num(dialect) + " PRIMARY KEY);\n"
                            + "INSERT INTO old_hist_tbl VALUES (1);\n");
            Flyway.configure().dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath()).load().migrate();
            int checksum;
            try (ResultSet rs = st.executeQuery(
                    "SELECT " + histCol(dialect, "checksum") + " FROM " + historyTable(dialect) + " WHERE " + histCol(dialect, "version") + " = '1'")) {
                assertTrue(rs.next());
                checksum = rs.getInt(1);
            }
            st.execute("DROP TABLE " + historyTable(dialect));
            // Shape produced by the previous plugin before the rework.
            if (dialect == SqlDialect.ORACLE) {
                st.execute("""
                        CREATE TABLE "flyway_schema_history" (
                          "installed_rank" NUMBER(10) NOT NULL,
                          "version" VARCHAR2(50),
                          "description" VARCHAR2(200) NOT NULL,
                          "type" VARCHAR2(20) NOT NULL,
                          "script" VARCHAR2(1000) NOT NULL,
                          "checksum" NUMBER(10),
                          "installed_by" VARCHAR2(100) NOT NULL,
                          "installed_on" TIMESTAMP DEFAULT SYSTIMESTAMP NOT NULL,
                          "execution_time" NUMBER(10) NOT NULL,
                          "success" NUMBER(1) NOT NULL,
                          PRIMARY KEY ("installed_rank")
                        )""");
            } else {
                st.execute("""
                        CREATE TABLE `flyway_schema_history` (
                          `installed_rank` INT NOT NULL,
                          `version` VARCHAR(50),
                          `description` VARCHAR(200) NOT NULL,
                          `type` VARCHAR(20) NOT NULL,
                          `script` VARCHAR(1000) NOT NULL,
                          `checksum` INT,
                          `installed_by` VARCHAR(100) NOT NULL,
                          `installed_on` TIMESTAMP NOT NULL DEFAULT NOW(),
                          `execution_time` INT NOT NULL,
                          `success` BOOLEAN NOT NULL,
                          PRIMARY KEY (`installed_rank`)
                        )""");
            }
            try (PreparedStatement ps = conn.prepareStatement(
                    "INSERT INTO " + historyTable(dialect)
                            + " (" + histCol(dialect, "installed_rank") + ", " + histCol(dialect, "version") + ", " + histCol(dialect, "description") + ", " + histCol(dialect, "type") + ", "
                            + histCol(dialect, "script") + ", " + histCol(dialect, "checksum") + ", " + histCol(dialect, "installed_by") + ", " + histCol(dialect, "execution_time") + ", " + histCol(dialect, "success") + ") "
                            + "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")) {
                ps.setInt(1, 1);
                ps.setString(2, "1");
                ps.setString(3, "init");
                ps.setString(4, "SQL");
                ps.setString(5, "V1__init.sql");
                ps.setInt(6, checksum);
                ps.setString(7, "DEFAULT");
                ps.setInt(8, 0);
                ps.setBoolean(9, true);
                assertEquals(1, ps.executeUpdate());
            }

            write(dir, "V2__upgrade.sql",
                    "INSERT INTO old_hist_tbl VALUES (2);\n");
            Flyway fw = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .load();
            MigrateResult upgrade = fw.migrate();
            assertEquals(1, upgrade.migrationsExecuted);
            assertEquals("2", upgrade.targetSchemaVersion);
            fw.validate();
            assertEquals(2, countRows(url, "SELECT COUNT(*) FROM old_hist_tbl"));
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void concurrentMigratorsSerializeBeforeHistoryEmptyHistoryAndLaterMigration(
            SqlDialect dialect, @TempDir Path dir) throws Exception {
        String url = newUrl(dialect);
        try (TrixDataSource ds = new TrixDataSource(url)) {
            StringBuilder v1 = new StringBuilder()
                    .append("CREATE TABLE conc_log (id ").append(num(dialect))
                    .append(" PRIMARY KEY, note ").append(vc(dialect, 20)).append(");\n");
            for (int i = 1; i <= 25; i++) {
                v1.append("INSERT INTO conc_log VALUES (").append(i)
                        .append(", 'v1');\n");
            }
            write(dir, "V1__init.sql", v1.toString());

            // Race before history creation on two independently configured Flyway instances.
            List<MigrateResult> first = runConcurrentMigrations(ds, dir, 2);
            assertEquals(1, first.stream().mapToInt(r -> r.migrationsExecuted).sum(),
                    first.toString());
            assertEquals(25, countRows(url, "SELECT COUNT(*) FROM conc_log"));
            assertEquals(1, countRows(url,
                    "SELECT COUNT(*) FROM " + historyTable(dialect) + " WHERE " + histCol(dialect, "version") + " = '1'"));

            // Empty history table: remove the V1 history row and app table, then race V1 again.
            try (Connection c = DriverManager.getConnection(url);
                 Statement st = c.createStatement()) {
                st.execute("DROP TABLE conc_log");
                st.executeUpdate(
                        "DELETE FROM " + historyTable(dialect) + " WHERE " + histCol(dialect, "version") + " = '1'");
            }
            List<MigrateResult> emptyHistory = runConcurrentMigrations(ds, dir, 2);
            assertEquals(1, emptyHistory.stream().mapToInt(r -> r.migrationsExecuted).sum(),
                    emptyHistory.toString());
            assertEquals(25, countRows(url, "SELECT COUNT(*) FROM conc_log"));
            assertEquals(1, countRows(url,
                    "SELECT COUNT(*) FROM " + historyTable(dialect) + " WHERE " + histCol(dialect, "version") + " = '1'"));

            // Race during a later migration V2.
            StringBuilder v2 = new StringBuilder();
            for (int i = 26; i <= 50; i++) {
                v2.append("INSERT INTO conc_log VALUES (").append(i)
                        .append(", 'v2');\n");
            }
            write(dir, "V2__later.sql", v2.toString());
            List<MigrateResult> later = runConcurrentMigrations(ds, dir, 2);
            assertEquals(1, later.stream().mapToInt(r -> r.migrationsExecuted).sum(),
                    later.toString());
            assertEquals(50, countRows(url, "SELECT COUNT(*) FROM conc_log"));
            assertEquals(1, countRows(url,
                    "SELECT COUNT(*) FROM " + historyTable(dialect) + " WHERE " + histCol(dialect, "version") + " = '2'"));
            Flyway.configure().dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath()).load().validate();
        }
    }

    private static List<MigrateResult> runConcurrentMigrations(
            TrixDataSource ds, Path dir, int workers) throws Exception {
        ExecutorService pool = Executors.newFixedThreadPool(workers);
        CountDownLatch ready = new CountDownLatch(workers);
        CountDownLatch start = new CountDownLatch(1);
        try {
            List<Future<MigrateResult>> futures = new ArrayList<>();
            for (int i = 0; i < workers; i++) {
                futures.add(pool.submit(() -> {
                    Flyway fw = Flyway.configure()
                            .dataSource(ds)
                            .locations("filesystem:" + dir.toAbsolutePath())
                            .load();
                    ready.countDown();
                    assertTrue(start.await(10, TimeUnit.SECONDS));
                    return fw.migrate();
                }));
            }
            assertTrue(ready.await(10, TimeUnit.SECONDS));
            start.countDown();
            List<MigrateResult> results = new ArrayList<>();
            for (Future<MigrateResult> f : futures) {
                results.add(f.get(40, TimeUnit.SECONDS));
            }
            return results;
        } finally {
            pool.shutdownNow();
        }
    }

    @Test
    void mysqlSchemaLifecycleExactNamesLookalikeViewOnlyAndSiblingSurvival(@TempDir Path dir)
            throws Exception {
        String dbName = "flyway-schema-mysql-" + UUID.randomUUID();
        String baseUrl = "jdbc:trixdb:mem:" + dbName + "?dialect=mysql&keepAlive=true";
        try (TrixDataSource ds = new TrixDataSource(baseUrl);
             Connection admin = DriverManager.getConnection(baseUrl);
             Statement st = admin.createStatement()) {
            st.execute("CREATE SCHEMA app");
            st.execute("CREATE SCHEMA app_extra");
            st.execute("CREATE SCHEMA view_only");
            st.execute("CREATE TABLE app_extra.keep_me (id BIGINT PRIMARY KEY, note VARCHAR(20))");
            st.executeUpdate("INSERT INTO app_extra.keep_me VALUES (1, 'sibling')");
            st.execute("CREATE VIEW view_only.v_only AS SELECT 1 AS x");
            write(dir, "V1__app.sql", "CREATE TABLE app_items (id BIGINT PRIMARY KEY);\n"
                    + "INSERT INTO app_items VALUES (1);\n");

            Flyway fw = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema("app")
                    .load();
            MigrateResult result = fw.migrate();
            assertEquals(1, result.migrationsExecuted);
            fw.validate();
            assertEquals(1, countRows(baseUrl, "SELECT COUNT(*) FROM app.app_items"));
            assertEquals(1, countRows(baseUrl, "SELECT COUNT(*) FROM app_extra.keep_me"));
            // Add a lookalike table matching the history name pattern in another
            // character position, then a later migration must still use the real table.
            st.execute("CREATE TABLE app.flywayXschemaXhistory (id BIGINT PRIMARY KEY)");
            st.executeUpdate("INSERT INTO app.flywayXschemaXhistory VALUES (99)");
            write(dir, "V2__app_more.sql", "INSERT INTO app_items VALUES (2);\n");
            Flyway fw2 = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema("app")
                    .load();
            assertEquals(1, fw2.migrate().migrationsExecuted);
            fw2.validate();
            assertEquals(2, countRows(baseUrl, "SELECT COUNT(*) FROM app.app_items"));
            assertEquals(1, countRows(baseUrl, "SELECT COUNT(*) FROM app.flywayXschemaXhistory"));

            // Clean requires explicit opt-in and is confined to the target schema.
            Flyway cleanDefault = Flyway.configure()
                    .dataSource(ds).locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema("app").load();
            assertThrows(FlywayException.class, cleanDefault::clean);

            Flyway clean = Flyway.configure()
                    .dataSource(ds).locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema("app").cleanDisabled(false).load();
            clean.clean();
            assertEquals(0, countRows(baseUrl,
                    "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = 'app'"));
            assertEquals(1, countRows(baseUrl, "SELECT COUNT(*) FROM app_extra.keep_me"));
            assertEquals(1, countRows(baseUrl,
                    "SELECT COUNT(*) FROM view_only.v_only"));

            // View-only schema is not empty; migrate refuses before history creation.
            Flyway viewFw = Flyway.configure()
                    .dataSource(ds).locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema("view_only").load();
            assertThrows(FlywayException.class, viewFw::migrate);
            assertEquals(0, countRows(baseUrl,
                    "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = 'view_only' AND table_name = 'flyway_schema_history'"));

            // Clean can remove the view from the view-only schema.
            Flyway cleanView = Flyway.configure()
                    .dataSource(ds).locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema("view_only").cleanDisabled(false).load();
            cleanView.clean();
            assertEquals(0, countRows(baseUrl,
                    "SELECT COUNT(*) FROM information_schema.views WHERE table_schema = 'view_only'"));
        }
    }

    @Test
    void oracleSchemaLifecycleExactNamesLookalikeViewOnlyAndSiblingSurvival(@TempDir Path dir)
            throws Exception {
        String dbName = "flyway-schema-oracle-" + UUID.randomUUID();
        String baseUrl = "jdbc:trixdb:mem:" + dbName + "?dialect=oracle&keepAlive=true";
        try (TrixDataSource ds = new TrixDataSource(baseUrl);
             Connection admin = DriverManager.getConnection(baseUrl);
             Statement st = admin.createStatement()) {
            st.execute("CREATE USER APP IDENTIFIED BY apppw");
            st.execute("GRANT CREATE SESSION TO APP");
            st.execute("CREATE USER APP_EXTRA IDENTIFIED BY extpw");
            st.execute("GRANT CREATE SESSION TO APP_EXTRA");
            st.execute("CREATE USER VIEW_ONLY IDENTIFIED BY viewpw");
            st.execute("GRANT CREATE SESSION TO VIEW_ONLY");
            st.execute("CREATE TABLE APP_EXTRA.keep_me (id NUMBER PRIMARY KEY, note VARCHAR2(20))");
            st.executeUpdate("INSERT INTO APP_EXTRA.keep_me VALUES (1, 'sibling')");
            st.execute("CREATE VIEW VIEW_ONLY.v_only AS SELECT 1 AS x FROM DUAL");
            write(dir, "V1__app.sql", "CREATE TABLE app_items (id NUMBER PRIMARY KEY);\n"
                    + "INSERT INTO app_items VALUES (1);\n");

            Flyway fw = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema("APP")
                    .load();
            MigrateResult result = fw.migrate();
            assertEquals(1, result.migrationsExecuted);
            fw.validate();
            assertEquals(1, countRows(baseUrl, "SELECT COUNT(*) FROM APP.app_items"));
            assertEquals(1, countRows(baseUrl, "SELECT COUNT(*) FROM APP_EXTRA.keep_me"));
            st.execute("CREATE TABLE APP.flywayXschemaXhistory (id NUMBER PRIMARY KEY)");
            st.executeUpdate("INSERT INTO APP.flywayXschemaXhistory VALUES (99)");
            write(dir, "V2__app_more.sql", "INSERT INTO app_items VALUES (2);\n");
            Flyway fw2 = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema("APP")
                    .load();
            assertEquals(1, fw2.migrate().migrationsExecuted);
            fw2.validate();
            assertEquals(2, countRows(baseUrl, "SELECT COUNT(*) FROM APP.app_items"));
            assertEquals(1, countRows(baseUrl, "SELECT COUNT(*) FROM APP.flywayXschemaXhistory"));

            Flyway cleanDefault = Flyway.configure()
                    .dataSource(ds).locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema("APP").load();
            assertThrows(FlywayException.class, cleanDefault::clean);

            Flyway clean = Flyway.configure()
                    .dataSource(ds).locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema("APP").cleanDisabled(false).load();
            clean.clean();
            assertEquals(0, countRows(baseUrl,
                    "SELECT COUNT(*) FROM ALL_OBJECTS WHERE OWNER = 'APP'"));
            assertEquals(1, countRows(baseUrl, "SELECT COUNT(*) FROM APP_EXTRA.keep_me"));
            assertEquals(1, countRows(baseUrl, "SELECT COUNT(*) FROM VIEW_ONLY.v_only"));

            Flyway viewFw = Flyway.configure()
                    .dataSource(ds).locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema("VIEW_ONLY").load();
            assertThrows(FlywayException.class, viewFw::migrate);
            assertEquals(0, countRows(baseUrl,
                    "SELECT COUNT(*) FROM ALL_TABLES WHERE OWNER = 'VIEW_ONLY' AND TABLE_NAME = 'FLYWAY_SCHEMA_HISTORY'"));

            Flyway cleanView = Flyway.configure()
                    .dataSource(ds).locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema("VIEW_ONLY").cleanDisabled(false).load();
            cleanView.clean();
            assertEquals(0, countRows(baseUrl,
                    "SELECT COUNT(*) FROM ALL_VIEWS WHERE OWNER = 'VIEW_ONLY'"));
        }
    }

    @Test
    void restrictedUserCannotCreateMigrationHistoryInForeignOracleSchema(@TempDir Path dir)
            throws Exception {
        String dbName = "flyway-restricted-" + UUID.randomUUID();
        String adminUrl = "jdbc:trixdb:mem:" + dbName + "?dialect=oracle&keepAlive=true";
        String restrictedUrl = "jdbc:trixdb:mem:" + dbName
                + "?dialect=oracle&user=LIMITED&password=limpw&keepAlive=true";
        try (Connection admin = DriverManager.getConnection(adminUrl);
             Statement st = admin.createStatement()) {
            st.execute("CREATE USER APP IDENTIFIED BY apppw");
            st.execute("GRANT CREATE SESSION TO APP");
            st.execute("CREATE USER LIMITED IDENTIFIED BY limpw");
            st.execute("GRANT CREATE SESSION TO LIMITED");
            st.execute("CREATE TABLE APP.existing_items (id NUMBER PRIMARY KEY)");
            st.executeUpdate("INSERT INTO APP.existing_items VALUES (1)");
            write(dir, "V1__restricted.sql",
                    "CREATE TABLE APP.restricted_new (id NUMBER PRIMARY KEY);\n");
        }
        try (TrixDataSource restrictedDs = new TrixDataSource(restrictedUrl)) {
            Flyway restricted = Flyway.configure()
                    .dataSource(restrictedDs)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema("APP")
                    .load();
            assertThrows(FlywayException.class, restricted::migrate);
        }
        assertEquals(0, countRows(adminUrl,
                "SELECT COUNT(*) FROM ALL_OBJECTS WHERE OWNER = 'APP' AND OBJECT_NAME = 'FLYWAY_SCHEMA_HISTORY'"));
        assertEquals(0, countRows(adminUrl,
                "SELECT COUNT(*) FROM ALL_OBJECTS WHERE OWNER = 'APP' AND OBJECT_NAME = 'RESTRICTED_NEW'"));
        assertEquals(1, countRows(adminUrl, "SELECT COUNT(*) FROM APP.existing_items"));
    }
}

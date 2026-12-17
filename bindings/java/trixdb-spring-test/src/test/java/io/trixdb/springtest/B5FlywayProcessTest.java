package io.trixdb.springtest;

import io.trixdb.jdbc.TrixDataSource;
import io.trixdb.jdbc.TrixDatabaseRegistry;
import io.trixdb.nativeffi.SqlDialect;
import org.flywaydb.core.Flyway;
import org.flywaydb.core.api.FlywayException;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.EnumSource;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.Statement;
import java.util.UUID;
import java.util.concurrent.TimeUnit;

import static org.junit.jupiter.api.Assertions.*;

/**
 * File-backed restarts through independent JVM processes, plus public schema
 * creation behavior.
 */
class B5FlywayProcessTest {

    @AfterEach
    void cleanup() {
        TrixDatabaseRegistry.defaultRegistry().closeAll();
    }

    private static String dialectName(SqlDialect d) {
        return d == SqlDialect.ORACLE ? "oracle" : "mysql";
    }

    private static String num(SqlDialect d) {
        return d == SqlDialect.ORACLE ? "NUMBER" : "BIGINT";
    }

    private static String vc(SqlDialect d, int len) {
        return d == SqlDialect.ORACLE ? "VARCHAR2(" + len + ")" : "VARCHAR(" + len + ")";
    }

    private record ProcessResult(int exitCode, String output) {}

    private static ProcessResult runProcess(String mode, String url, Path dir) throws Exception {
        String cp = System.getProperty("surefire.test.class.path");
        if (cp == null || cp.isBlank()) {
            cp = System.getProperty("java.class.path");
        }
        String javaBin = Path.of(System.getProperty("java.home"), "bin",
                System.getProperty("os.name").toLowerCase().startsWith("win") ? "java.exe" : "java")
                .toString();
        ProcessBuilder pb = new ProcessBuilder(
                javaBin, "-cp", cp,
                "io.trixdb.springtest.FlywayFileProcessMain",
                mode, url, dir.toString());
        pb.redirectErrorStream(true);
        Process process = pb.start();
        String output = new String(process.getInputStream().readAllBytes(), StandardCharsets.UTF_8);
        assertTrue(process.waitFor(60, TimeUnit.SECONDS), "process timed out: " + output);
        return new ProcessResult(process.exitValue(), output);
    }

    private static int count(String url, String sql) throws Exception {
        try (Connection c = DriverManager.getConnection(url);
             Statement st = c.createStatement();
             ResultSet rs = st.executeQuery(sql)) {
            assertTrue(rs.next());
            return rs.getInt(1);
        }
    }

    private static String value(String url, String sql) throws Exception {
        try (Connection c = DriverManager.getConnection(url);
             Statement st = c.createStatement();
             ResultSet rs = st.executeQuery(sql)) {
            assertTrue(rs.next());
            return rs.getString(1);
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void fileBackedIndependentProcessRestartsPersistHistoryAndRecover(
            SqlDialect dialect, @TempDir Path tempDir) throws Exception {
        Path dbPath = tempDir.resolve("store");
        Path migrations = tempDir.resolve("migrations");
        Files.createDirectories(migrations);
        String url = "jdbc:trixdb:file:" + dbPath.toAbsolutePath()
                + "?dialect=" + dialectName(dialect);

        Files.writeString(migrations.resolve("V1__init.sql"),
                "CREATE TABLE file_orders (id " + num(dialect) + " PRIMARY KEY, note "
                        + vc(dialect, 30) + ");\n"
                        + "INSERT INTO file_orders VALUES (1, 'v1');\n");

        ProcessResult p1 = runProcess("migrate", url, migrations);
        assertEquals(0, p1.exitCode(), p1.output());
        assertTrue(p1.output().contains("migrated=1"), p1.output());
        assertEquals(1, count(url, "SELECT COUNT(*) FROM file_orders"));

        Files.writeString(migrations.resolve("V2__upgrade.sql"),
                "ALTER TABLE file_orders ADD COLUMN status " + vc(dialect, 16) + ";\n"
                        + "UPDATE file_orders SET status = 'ready' WHERE id = 1;\n");
        ProcessResult p2 = runProcess("migrate", url, migrations);
        assertEquals(0, p2.exitCode(), p2.output());
        assertTrue(p2.output().contains("migrated=1"), p2.output());
        assertTrue(p2.output().contains("target=2"), p2.output());
        ProcessResult v2 = runProcess("validate", url, migrations);
        assertEquals(0, v2.exitCode(), v2.output());
        assertEquals("ready", value(url, "SELECT status FROM file_orders WHERE id = 1"));

        Files.writeString(migrations.resolve("R__seed.sql"),
                "UPDATE file_orders SET status = 'seed-1' WHERE id = 1;\n");
        ProcessResult p3 = runProcess("migrate", url, migrations);
        assertEquals(0, p3.exitCode(), p3.output());
        assertTrue(p3.output().contains("migrated=1"), p3.output());
        assertEquals("seed-1", value(url, "SELECT status FROM file_orders WHERE id = 1"));

        Files.writeString(migrations.resolve("R__seed.sql"),
                "UPDATE file_orders SET status = 'seed-2' WHERE id = 1;\n");
        ProcessResult p4 = runProcess("migrate", url, migrations);
        assertEquals(0, p4.exitCode(), p4.output());
        assertTrue(p4.output().contains("migrated=1"), p4.output());
        assertEquals("seed-2", value(url, "SELECT status FROM file_orders WHERE id = 1"));

        // Failure recovery after a new process: partial DDL is implicit-committed
        // in TrixDB, so manual cleanup precedes repair + fixed migration.
        Files.writeString(migrations.resolve("V3__partial.sql"),
                "CREATE TABLE file_partial (id " + num(dialect) + " PRIMARY KEY);\n"
                        + "INSERT INTO missing_file_tbl VALUES (1);\n");
        ProcessResult failed = runProcess("migrate-expect-fail", url, migrations);
        assertEquals(0, failed.exitCode(), failed.output());
        assertTrue(failed.output().contains("failed="), failed.output());
        assertEquals(0, count(url, "SELECT COUNT(*) FROM file_partial"));
        try (Connection c = DriverManager.getConnection(url);
             Statement st = c.createStatement()) {
            st.execute("DROP TABLE file_partial");
        }

        Files.writeString(migrations.resolve("V3__partial.sql"),
                "CREATE TABLE file_partial (id " + num(dialect) + " PRIMARY KEY);\n"
                        + "INSERT INTO file_partial VALUES (3);\n");
        ProcessResult recovered = runProcess("repair-migrate", url, migrations);
        assertEquals(0, recovered.exitCode(), recovered.output());
        assertTrue(recovered.output().contains("migrated=1"), recovered.output());
        assertTrue(recovered.output().contains("target=3"), recovered.output());
        ProcessResult validated = runProcess("validate", url, migrations);
        assertEquals(0, validated.exitCode(), validated.output());
        assertEquals(1, count(url, "SELECT COUNT(*) FROM file_partial"));
        assertEquals("seed-2", value(url, "SELECT status FROM file_orders WHERE id = 1"));
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void flywayRespectsSchemaProvisioningAndViewOnlySchemaIsNotEmpty(
            SqlDialect dialect, @TempDir Path dir) throws Exception {
        String baseName = "flyway-create-" + dialect + "-" + UUID.randomUUID();
        String baseUrl = "jdbc:trixdb:mem:" + baseName
                + "?dialect=" + dialectName(dialect) + "&keepAlive=true";
        String schemaName = dialect == SqlDialect.ORACLE ? "NEW_SCHEMA" : "new_schema";
        String viewSchema = dialect == SqlDialect.ORACLE ? "VIEW_SCHEMA" : "view_schema";
        try (TrixDataSource ds = new TrixDataSource(baseUrl);
             Connection admin = DriverManager.getConnection(baseUrl);
             Statement st = admin.createStatement()) {
            if (dialect == SqlDialect.ORACLE) {
                st.execute("CREATE USER " + viewSchema + " IDENTIFIED BY viewpw");
                st.execute("GRANT CREATE SESSION TO " + viewSchema);
                st.execute("CREATE VIEW " + viewSchema + ".v_only AS SELECT 1 AS x FROM DUAL");
            } else {
                st.execute("CREATE SCHEMA " + viewSchema);
                st.execute("CREATE VIEW " + viewSchema + ".v_only AS SELECT 1 AS x");
            }

            // Non-empty view-only schema is refused before history creation.
            Files.writeString(dir.resolve("V1__schema.sql"),
                    "CREATE TABLE created_items (id " + num(dialect) + " PRIMARY KEY);\n");
            Flyway viewFw = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema(viewSchema)
                    .load();
            assertThrows(FlywayException.class, viewFw::migrate);
            assertEquals(0, count(baseUrl,
                    dialect == SqlDialect.ORACLE
                            ? "SELECT COUNT(*) FROM ALL_TABLES WHERE OWNER = '" + viewSchema
                              + "' AND TABLE_NAME = 'FLYWAY_SCHEMA_HISTORY'"
                            : "SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = '"
                              + viewSchema + "' AND TABLE_NAME = 'flyway_schema_history'"));

            Flyway createFw = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir.toAbsolutePath())
                    .defaultSchema(schemaName)
                    .load();
            if (dialect == SqlDialect.ORACLE) {
                FlywayException error = assertThrows(FlywayException.class, createFw::migrate);
                assertTrue(error.getMessage().contains("Provision Oracle schema"), error.getMessage());
                assertEquals(0, count(baseUrl,
                        "SELECT COUNT(*) FROM ALL_USERS WHERE USERNAME = '" + schemaName + "'"));
                st.execute("CREATE USER " + schemaName + " IDENTIFIED BY test_schema_pw");
                st.execute("GRANT CREATE SESSION TO " + schemaName);
            }
            assertEquals(1, createFw.migrate().migrationsExecuted);
            createFw.validate();
            assertEquals(1, count(baseUrl,
                    dialect == SqlDialect.ORACLE
                            ? "SELECT COUNT(*) FROM ALL_TABLES WHERE OWNER = '" + schemaName
                              + "' AND TABLE_NAME = 'CREATED_ITEMS'"
                            : "SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = '"
                              + schemaName + "' AND TABLE_NAME = 'created_items'"));
            assertEquals(1, count(baseUrl,
                    dialect == SqlDialect.ORACLE
                            ? "SELECT COUNT(*) FROM ALL_USERS WHERE USERNAME = '" + schemaName + "'"
                            : "SELECT COUNT(*) FROM INFORMATION_SCHEMA.SCHEMATA WHERE SCHEMA_NAME = '"
                              + schemaName + "'"));
        }
    }
}

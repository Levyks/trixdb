package io.trixdb.springtest;

import io.trixdb.jdbc.TrixDataSource;
import io.trixdb.jdbc.TrixDatabaseRegistry;
import io.trixdb.jdbc.TrixEmbeddedDatabase;
import io.trixdb.jdbc.TrixEmbeddedTemplate;
import io.trixdb.nativeffi.SqlDialect;
import org.flywaydb.core.Flyway;
import org.flywaydb.core.api.FlywayException;
import org.flywaydb.core.api.output.MigrateResult;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.EnumSource;
import org.springframework.boot.builder.SpringApplicationBuilder;
import org.springframework.context.ConfigurableApplicationContext;

import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.Statement;
import java.util.HashSet;
import java.util.Set;
import java.util.UUID;

import static org.junit.jupiter.api.Assertions.*;

/**
 * B5 acceptance tests: JDBC metadata vs engine catalog parity (including
 * multi-user visibility), real Flyway migrate/validate/upgrade/failure-recovery/
 * repeated-startup on both MySQL and Oracle profiles, second application instance
 * visibility, and B4 template capture over Flyway-migrated seeds.
 */
class B5MetadataAndFlywayTest {

    @AfterEach
    void cleanup() {
        TrixDatabaseRegistry.defaultRegistry().closeAll();
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void jdbcMetadataMatchesEngineCatalogAndMultiUserVisibility(SqlDialect dialect) throws Exception {
        String dbName = "b5-meta-" + dialect + "-" + UUID.randomUUID();
        String dialectStr = dialect == SqlDialect.ORACLE ? "oracle" : "mysql";
        String adminUrl = "jdbc:trixdb:mem:" + dbName + "?dialect=" + dialectStr + "&keepAlive=true";

        try (Connection admin = DriverManager.getConnection(adminUrl);
             Statement st = admin.createStatement()) {
            if (dialect == SqlDialect.ORACLE) {
                st.execute("CREATE TABLE public_items (id NUMBER PRIMARY KEY, title VARCHAR2(64) NOT NULL)");
                st.execute("CREATE TABLE secret_items (id NUMBER PRIMARY KEY, secret VARCHAR2(64))");
            } else {
                st.execute("CREATE TABLE public_items (id BIGINT PRIMARY KEY, title VARCHAR(64) NOT NULL)");
                st.execute("CREATE TABLE secret_items (id BIGINT PRIMARY KEY, secret VARCHAR(64))");
            }

            // Admin sees both tables, their columns, and primary keys
            DatabaseMetaData md = admin.getMetaData();
            Set<String> adminTables = readColumn(md.getTables(null, null, "%", new String[]{"TABLE"}), "TABLE_NAME");
            assertTrue(containsIgnoreCase(adminTables, "public_items"), "Admin must see public_items: " + adminTables);
            assertTrue(containsIgnoreCase(adminTables, "secret_items"), "Admin must see secret_items: " + adminTables);

            Set<String> cols = readColumn(md.getColumns(null, null, "public_items", "%"), "COLUMN_NAME");
            assertTrue(containsIgnoreCase(cols, "id"), "Missing id column: " + cols);
            assertTrue(containsIgnoreCase(cols, "title"), "Missing title column: " + cols);

            Set<String> pks = readColumn(md.getPrimaryKeys(null, null, "public_items"), "COLUMN_NAME");
            assertTrue(containsIgnoreCase(pks, "id"), "Missing PK column id: " + pks);

            // Multi-user catalog visibility check on Oracle (CREATE USER + GRANT SELECT)
            if (dialect == SqlDialect.ORACLE) {
                st.execute("CREATE USER reader IDENTIFIED BY readerpw");
                st.execute("GRANT CREATE SESSION TO reader");
                st.execute("GRANT SELECT ON public_items TO reader");

                String readerUrl = "jdbc:trixdb:mem:" + dbName + "?dialect=oracle&user=READER&password=readerpw";
                try (Connection reader = DriverManager.getConnection(readerUrl)) {
                    Set<String> readerTables = readColumn(
                            reader.getMetaData().getTables(null, null, "%", new String[]{"TABLE"}),
                            "TABLE_NAME");
                    assertTrue(containsIgnoreCase(readerTables, "public_items"),
                            "Reader must see granted public_items: " + readerTables);
                    assertFalse(containsIgnoreCase(readerTables, "secret_items"),
                            "Reader must NOT see ungranted secret_items: " + readerTables);
                }
            }
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void flywayMigrateValidateUpgradeFailureRecoveryAndRepeatedStartup(
            SqlDialect dialect, @TempDir Path migrationsDir) throws Exception {
        String dialectStr = dialect == SqlDialect.ORACLE ? "oracle" : "mysql";
        String dbName = "b5-flyway-" + dialect + "-" + UUID.randomUUID();
        String url = "jdbc:trixdb:mem:" + dbName + "?dialect=" + dialectStr + "&keepAlive=true";

        Path v1Dir = migrationsDir.resolve("v1");
        Files.createDirectories(v1Dir);
        String v1Sql = dialect == SqlDialect.ORACLE
                ? "CREATE TABLE fw_orders (id NUMBER PRIMARY KEY, code VARCHAR2(32) NOT NULL);\n"
                  + "INSERT INTO fw_orders VALUES (1, 'INIT');\n"
                : "CREATE TABLE fw_orders (id BIGINT PRIMARY KEY, code VARCHAR(32) NOT NULL);\n"
                  + "INSERT INTO fw_orders VALUES (1, 'INIT');\n";
        Files.writeString(v1Dir.resolve("V1__init.sql"), v1Sql);

        // 1. Initial migrate + validate
        try (TrixDataSource ds = new TrixDataSource(url)) {
            Flyway fw1 = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + v1Dir.toAbsolutePath())
                    .load();
            MigrateResult res1 = fw1.migrate();
            assertEquals(1, res1.migrationsExecuted);
            assertEquals("1", res1.targetSchemaVersion);
            fw1.validate();

            // 2. Repeated startup is idempotent (0 migrations executed)
            MigrateResult resRepeat = fw1.migrate();
            assertEquals(0, resRepeat.migrationsExecuted);

            // 3. Upgrade: add V2 + repeatable R__seed
            String v2Sql = dialect == SqlDialect.ORACLE
                    ? "ALTER TABLE fw_orders ADD status VARCHAR2(16);\n"
                      + "UPDATE fw_orders SET status = 'READY' WHERE id = 1;\n"
                    : "ALTER TABLE fw_orders ADD COLUMN status VARCHAR(16);\n"
                      + "UPDATE fw_orders SET status = 'READY' WHERE id = 1;\n";
            Files.writeString(v1Dir.resolve("V2__add_status.sql"), v2Sql);
            Files.writeString(v1Dir.resolve("R__ensure_seed.sql"),
                    "UPDATE fw_orders SET code = 'SEEDED' WHERE id = 1;\n");

            Flyway fw2 = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + v1Dir.toAbsolutePath())
                    .load();
            MigrateResult res2 = fw2.migrate();
            assertEquals(2, res2.migrationsExecuted);
            assertEquals("2", res2.targetSchemaVersion);
            fw2.validate();

            // 4. Failed migration + repair + recovery
            Files.writeString(v1Dir.resolve("V3__broken.sql"), "CREATE TABLE broken_syntax (;\n");
            Flyway fwBroken = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + v1Dir.toAbsolutePath())
                    .load();
            assertThrows(FlywayException.class, fwBroken::migrate);

            // Repair failed history entry, fix V3 script, and re-migrate
            fwBroken.repair();
            String v3Fixed = dialect == SqlDialect.ORACLE
                    ? "CREATE TABLE fw_audit (id NUMBER PRIMARY KEY, note VARCHAR2(64));\n"
                    : "CREATE TABLE fw_audit (id BIGINT PRIMARY KEY, note VARCHAR(64));\n";
            Files.writeString(v1Dir.resolve("V3__broken.sql"), v3Fixed);
            Flyway fwRecovered = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + v1Dir.toAbsolutePath())
                    .load();
            MigrateResult res3 = fwRecovered.migrate();
            assertEquals(1, res3.migrationsExecuted);
            assertEquals("3", res3.targetSchemaVersion);
            fwRecovered.validate();
        }

        // 5. Second independent connection / application instance sees committed schema and data
        try (Connection c2 = DriverManager.getConnection(url);
             Statement st = c2.createStatement();
             ResultSet rs = st.executeQuery("SELECT code, status FROM fw_orders WHERE id = 1")) {
            assertTrue(rs.next());
            assertEquals("SEEDED", rs.getString(1));
            assertEquals("READY", rs.getString(2));
        }
    }

    @Test
    void springBootAutoFlywayPlusHibernateValidateAndTemplateFork(@TempDir Path migrationsDir) throws Exception {
        // B4 repeat with Flyway seeds + Spring Boot Flyway auto-configuration!
        String v1Sql = """
                CREATE TABLE shop_orders (
                    id BIGINT PRIMARY KEY,
                    customer_name VARCHAR(64) NOT NULL,
                    total_amount DECIMAL(12, 2) NOT NULL,
                    status VARCHAR(32) NOT NULL,
                    version BIGINT NOT NULL
                );
                CREATE TABLE order_lines (
                    id BIGINT PRIMARY KEY,
                    order_id BIGINT NOT NULL,
                    sku VARCHAR(32) NOT NULL,
                    qty INT NOT NULL,
                    unit_price DECIMAL(10, 2) NOT NULL,
                    CONSTRAINT fk_order_lines_order FOREIGN KEY (order_id) REFERENCES shop_orders(id)
                );
                CREATE TABLE audit_logs (
                    id BIGINT PRIMARY KEY,
                    event_type VARCHAR(32) NOT NULL
                );
                CREATE TABLE audit_log_seq (
                    next_val BIGINT
                );
                CREATE TABLE identity_logs (
                    id BIGINT AUTO_INCREMENT PRIMARY KEY,
                    event_type VARCHAR(32) NOT NULL
                );
                INSERT INTO audit_log_seq VALUES (1);
                INSERT INTO shop_orders VALUES (10, 'FlywaySeed', 99.50, 'OPEN', 0);
                """;
        Files.writeString(migrationsDir.resolve("V1__schema_and_seed.sql"), v1Sql);

        // Migrate once on a seed database and capture a B4 template
        TrixEmbeddedTemplate template;
        try (TrixEmbeddedDatabase seed = TrixEmbeddedDatabase.inMemory()) {
            Flyway.configure()
                    .dataSource(seed.dataSource(SqlDialect.MY_SQL))
                    .locations("filesystem:" + migrationsDir.toAbsolutePath())
                    .load()
                    .migrate();
            template = seed.template();
        }

        // Fork two isolated children from the Flyway-migrated template and verify isolation
        try (template;
             TrixEmbeddedDatabase childA = template.fork();
             TrixEmbeddedDatabase childB = template.fork()) {
            try (Connection ca = childA.dataSource(SqlDialect.MY_SQL).getConnection();
                 Statement sa = ca.createStatement()) {
                sa.executeUpdate("INSERT INTO shop_orders VALUES (11, 'ChildAOnly', 10.00, 'OPEN', 0)");
                try (ResultSet rs = sa.executeQuery("SELECT COUNT(*) FROM shop_orders")) {
                    assertTrue(rs.next());
                    assertEquals(2, rs.getInt(1));
                }
            }
            try (Connection cb = childB.dataSource(SqlDialect.MY_SQL).getConnection();
                 Statement sb = cb.createStatement()) {
                try (ResultSet rs = sb.executeQuery("SELECT COUNT(*) FROM shop_orders")) {
                    assertTrue(rs.next());
                    assertEquals(1, rs.getInt(1));
                }
            }
        }

        // Also prove Spring Boot FlywayAutoConfiguration + Hibernate ddl-auto=validate together!
        String dbName = "b5-spring-fw-" + UUID.randomUUID();
        String url = "jdbc:trixdb:mem:" + dbName + "?dialect=mysql&keepAlive=true";
        try (ConfigurableApplicationContext ctx = new SpringApplicationBuilder(OrderApp.class)
                .properties(
                        "spring.datasource.url=" + url,
                        "spring.datasource.driver-class-name=io.trixdb.jdbc.TrixDriver",
                        "spring.flyway.enabled=true",
                        "spring.flyway.locations=filesystem:" + migrationsDir.toAbsolutePath(),
                        "spring.jpa.database-platform=org.hibernate.dialect.MySQLDialect",
                        "spring.jpa.hibernate.ddl-auto=validate",
                        "spring.jpa.open-in-view=false"
                )
                .run()) {
            ShopOrderRepository repo = ctx.getBean(ShopOrderRepository.class);
            assertEquals(1L, repo.count());
            assertEquals("FlywaySeed", repo.findById(10L).orElseThrow().getCustomerName());
        }
    }

    private static Set<String> readColumn(ResultSet rs, String col) throws Exception {
        Set<String> values = new HashSet<>();
        try (rs) {
            while (rs.next()) {
                String v = rs.getString(col);
                if (v != null) values.add(v);
            }
        }
        return values;
    }

    private static boolean containsIgnoreCase(Set<String> set, String target) {
        return set.stream().anyMatch(s -> s.equalsIgnoreCase(target));
    }
}

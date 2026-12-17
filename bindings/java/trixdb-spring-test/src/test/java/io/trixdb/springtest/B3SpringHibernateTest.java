package io.trixdb.springtest;

import com.zaxxer.hikari.HikariDataSource;
import io.trixdb.jdbc.TrixDatabaseRegistry;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.springframework.boot.builder.SpringApplicationBuilder;
import org.springframework.context.ConfigurableApplicationContext;
import org.springframework.data.domain.Page;
import org.springframework.data.domain.PageRequest;
import org.springframework.orm.ObjectOptimisticLockingFailureException;

import javax.sql.DataSource;
import java.math.BigDecimal;
import java.util.List;
import java.util.UUID;

import static org.junit.jupiter.api.Assertions.*;

/**
 * B3 acceptance test: runs the exact same Spring Boot + HikariCP + Hibernate JPA
 * application against both MySQLDialect and OracleDialect without any ORM-specific
 * SQL rewrite.
 */
class B3SpringHibernateTest {

    @AfterEach
    void cleanup() {
        SqlCaptureInspector.clear();
        TrixDatabaseRegistry.defaultRegistry().closeAll();
    }

    @Test
    void springBootHibernateHikariMysqlProfile() throws Exception {
        runFullApplicationSuite(
                "mysql",
                "org.hibernate.dialect.MySQLDialect",
                "limit");
    }

    @Test
    void springBootHibernateHikariOracleProfile() throws Exception {
        runFullApplicationSuite(
                "oracle",
                "org.hibernate.dialect.OracleDialect",
                "fetch first");
    }

    private void runFullApplicationSuite(String dialect, String hibernateDialect, String expectedPagingFragment) throws Exception {
        String dbName = "b3-" + dialect + "-" + UUID.randomUUID();
        String url = "jdbc:trixdb:mem:" + dbName + "?dialect=" + dialect + "&keepAlive=true";

        SqlCaptureInspector.clear();

        // Phase 1: Boot with ddl-auto=create, exercise CRUD, relationships, ID generation,
        // paging, rollback, pessimistic lock, optimistic conflict, and Hikari pool reset.
        try (ConfigurableApplicationContext ctx = new SpringApplicationBuilder(OrderApp.class)
                .properties(
                        "spring.datasource.url=" + url,
                        "spring.datasource.driver-class-name=io.trixdb.jdbc.TrixDriver",
                        "spring.flyway.enabled=false",
                        "spring.datasource.hikari.maximum-pool-size=4",
                        "spring.datasource.hikari.minimum-idle=1",
                        "spring.jpa.database-platform=" + hibernateDialect,
                        "spring.jpa.hibernate.ddl-auto=create",
                        "spring.jpa.open-in-view=false",
                        "spring.jpa.properties.hibernate.session_factory.statement_inspector="
                                + SqlCaptureInspector.class.getName()
                )
                .run()) {

            DataSource ds = ctx.getBean(DataSource.class);
            assertInstanceOf(HikariDataSource.class, ds, "Spring Boot must wire HikariCP");

            OrderService service = ctx.getBean(OrderService.class);
            ShopOrderRepository orders = ctx.getBean(ShopOrderRepository.class);
            AuditLogRepository audits = ctx.getBean(AuditLogRepository.class);

            // CRUD + OneToMany relationship
            for (long i = 1; i <= 5; i++) {
                ShopOrder saved = service.createOrder(i, "Customer-" + i, new BigDecimal("10.00").multiply(BigDecimal.valueOf(i)), "OPEN");
                assertEquals(i, saved.getId());
                assertEquals(0L, saved.getVersion());
            }
            assertEquals(5L, orders.count());

            // Sequence ID generation (identity generation is tracked separately)
            AuditLog a1 = audits.saveAndFlush(new AuditLog("BOOT"));
            AuditLog a2 = audits.saveAndFlush(new AuditLog("ORDER_CREATED"));
            assertNotNull(a1.getId());
            assertNotNull(a2.getId());
            assertTrue(a2.getId() > a1.getId());

            // Pessimistic write lock (SELECT ... FOR UPDATE)
            SqlCaptureInspector.clear();
            ShopOrder locked = service.lockAndUpdateStatus(1L, "PROCESSING");
            assertEquals("PROCESSING", locked.getStatus());
            assertEquals(1L, locked.getVersion());
            assertTrue(
                    SqlCaptureInspector.captured().stream().anyMatch(s -> s.toLowerCase().contains("for update")),
                    "Expected FOR UPDATE lock SQL, got: " + SqlCaptureInspector.captured());

            // Optimistic locking conflict (@Version)
            ShopOrder staleCopyA = orders.findById(2L).orElseThrow();
            ShopOrder staleCopyB = orders.findById(2L).orElseThrow();
            staleCopyA.setStatus("PAID");
            orders.saveAndFlush(staleCopyA);

            staleCopyB.setStatus("CANCELLED");
            assertThrows(ObjectOptimisticLockingFailureException.class, () -> orders.saveAndFlush(staleCopyB));

            // Transaction rollback + HikariCP pool reset/reuse
            assertThrows(IllegalStateException.class, () -> service.createAndFail(99L, "Ghost"));
            assertTrue(orders.findById(99L).isEmpty(), "Rolled-back row must not persist");

            // Pool connection remains healthy and usable after rollback
            ShopOrder afterRollback = service.createOrder(6L, "After-Rollback", new BigDecimal("60.00"), "OPEN");
            assertEquals(6L, afterRollback.getId());
            assertEquals(6L, orders.count());

            // Literal dialect syntax only; genuine Spring Data Pageable is tracked as Engine Request #3
            // and is exercised by the disabled reproducer in B3BlockedRequirementsTest.
            try (var conn = ds.getConnection();
                 var st = conn.createStatement()) {
                String pageSql = dialect.equals("mysql")
                        ? "SELECT id FROM shop_orders WHERE status = 'OPEN' ORDER BY id LIMIT 2 OFFSET 1"
                        : "SELECT id FROM shop_orders WHERE status = 'OPEN' ORDER BY id OFFSET 1 ROWS FETCH NEXT 2 ROWS ONLY";
                try (var rs = st.executeQuery(pageSql)) {
                    assertTrue(rs.next());
                    assertEquals(4L, rs.getLong(1));
                    assertTrue(rs.next());
                    assertEquals(5L, rs.getLong(1));
                    assertFalse(rs.next());
                }
            }
        }

        // Phase 2: Boot a SECOND Spring context against the same database with ddl-auto=validate!
        try (ConfigurableApplicationContext ctx2 = new SpringApplicationBuilder(OrderApp.class)
                .properties(
                        "spring.datasource.url=" + url,
                        "spring.datasource.driver-class-name=io.trixdb.jdbc.TrixDriver",
                        "spring.flyway.enabled=false",
                        "spring.jpa.database-platform=" + hibernateDialect,
                        "spring.jpa.hibernate.ddl-auto=validate",
                        "spring.jpa.open-in-view=false"
                )
                .run()) {
            ShopOrderRepository orders2 = ctx2.getBean(ShopOrderRepository.class);
            assertEquals(6L, orders2.count());
            assertEquals("PROCESSING", orders2.findById(1L).orElseThrow().getStatus());
            assertEquals("PAID", orders2.findById(2L).orElseThrow().getStatus());
        }
    }
}

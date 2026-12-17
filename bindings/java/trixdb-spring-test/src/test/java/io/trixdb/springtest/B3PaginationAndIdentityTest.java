package io.trixdb.springtest;

import io.trixdb.jdbc.TrixDatabaseRegistry;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.springframework.boot.builder.SpringApplicationBuilder;
import org.springframework.context.ConfigurableApplicationContext;
import org.springframework.data.domain.Page;
import org.springframework.data.domain.PageRequest;

import java.math.BigDecimal;
import java.util.List;
import java.util.Locale;
import java.util.UUID;

import static org.junit.jupiter.api.Assertions.*;

/** Real Hibernate pagination and generated-key workflows on both profiles. */
class B3PaginationAndIdentityTest {

    @AfterEach
    void cleanup() {
        SqlCaptureInspector.clear();
        TrixDatabaseRegistry.defaultRegistry().closeAll();
    }

    @Test
    void mysqlBoundPaginationThroughSpringData() throws Exception {
        runPageable("mysql", "org.hibernate.dialect.MySQLDialect");
    }

    @Test
    void oracleBoundPaginationThroughSpringData() throws Exception {
        runPageable("oracle", "org.hibernate.dialect.OracleDialect");
    }

    private void runPageable(String dialect, String hibernateDialect) throws Exception {
        String dbName = "b3-page-" + dialect + "-" + UUID.randomUUID();
        String url = "jdbc:trixdb:mem:" + dbName + "?dialect=" + dialect + "&keepAlive=true";
        try (ConfigurableApplicationContext ctx = new SpringApplicationBuilder(OrderApp.class)
                .properties(
                        "spring.datasource.url=" + url,
                        "spring.datasource.driver-class-name=io.trixdb.jdbc.TrixDriver",
                        "spring.flyway.enabled=false",
                        "spring.jpa.database-platform=" + hibernateDialect,
                        "spring.jpa.hibernate.ddl-auto=create",
                        "spring.jpa.open-in-view=false",
                        "spring.jpa.properties.hibernate.session_factory.statement_inspector="
                                + SqlCaptureInspector.class.getName()
                )
                .run()) {
            OrderService service = ctx.getBean(OrderService.class);
            ShopOrderRepository orders = ctx.getBean(ShopOrderRepository.class);
            for (long i = 1; i <= 5; i++) {
                service.createOrder(i, "Customer-" + i, new BigDecimal("10.00"), "OPEN");
            }
            SqlCaptureInspector.clear();
            Page<ShopOrder> page = orders.findByStatusOrderByIdAsc("OPEN", PageRequest.of(1, 2));
            assertEquals(List.of(3L, 4L), page.getContent().stream().map(ShopOrder::getId).toList());
            assertEquals(5, page.getTotalElements());
            assertTrue(SqlCaptureInspector.captured().stream()
                    .map(sql -> sql.toLowerCase(Locale.ROOT))
                    .anyMatch(sql -> sql.matches(".*\\blimit\\s+\\?\\s*,\\s*\\?.*")
                            || sql.contains("limit ? offset ?")
                            || sql.matches(".*offset \\? rows fetch (?:first|next) \\? rows only.*")),
                    () -> "Expected bound offset and limit in " + SqlCaptureInspector.captured());
        }
    }

    @Test
    void mysqlIdentityGenerationThroughHibernate() throws Exception {
        runIdentity("mysql", "org.hibernate.dialect.MySQLDialect");
    }

    @Test
    void oracleIdentityGenerationThroughHibernate() throws Exception {
        runIdentity("oracle", "org.hibernate.dialect.OracleDialect");
    }

    private void runIdentity(String dialect, String hibernateDialect) throws Exception {
        String dbName = "b3-ident-" + dialect + "-" + UUID.randomUUID();
        String url = "jdbc:trixdb:mem:" + dbName + "?dialect=" + dialect + "&keepAlive=true";
        try (ConfigurableApplicationContext ctx = new SpringApplicationBuilder(OrderApp.class)
                .properties(
                        "spring.datasource.url=" + url,
                        "spring.datasource.driver-class-name=io.trixdb.jdbc.TrixDriver",
                        "spring.flyway.enabled=false",
                        "spring.jpa.database-platform=" + hibernateDialect,
                        "spring.jpa.hibernate.ddl-auto=create",
                        "spring.jpa.open-in-view=false"
                )
                .run()) {
            IdentityLogRepository repo = ctx.getBean(IdentityLogRepository.class);
            IdentityLog first = repo.saveAndFlush(new IdentityLog("ONE"));
            IdentityLog second = repo.saveAndFlush(new IdentityLog("TWO"));
            assertNotNull(first.getId());
            assertNotNull(second.getId());
            assertTrue(second.getId() > first.getId());
        }
    }
}

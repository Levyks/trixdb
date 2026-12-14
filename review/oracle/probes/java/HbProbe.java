import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.Statement;
import java.util.Properties;

import javax.persistence.Column;
import javax.persistence.Entity;
import javax.persistence.Id;
import javax.persistence.Table;

import org.hibernate.SessionFactory;
import org.hibernate.boot.registry.StandardServiceRegistryBuilder;
import org.hibernate.cfg.Configuration;

/**
 * Hibernate startup reproduction probe. The original application symptom was
 * a hang during startup; Hibernate's SessionFactory bootstrap exercises
 * DatabaseMetaData introspection (hbm2ddl validation) plus sequence/em
 * dialect negotiation, exactly the territory MetaProbe covers in isolation.
 *
 * A watchdog thread aborts the JVM if bootstrap exceeds the deadline so a
 * hang is reported as such instead of blocking the probe forever.
 */
public class HbProbe {

    @Entity(name = "Person")
    @Table(name = "HB_PERSON")
    public static class Person {
        @Id
        @Column(name = "ID")
        public long id;

        @Column(name = "NAME")
        public String name;
    }

    public static void main(String[] args) throws Exception {
        String url = args.length > 0 ? args[0] : "jdbc:oracle:thin:@127.0.0.1:15299/XE";

        Thread watchdog = new Thread(() -> {
            try {
                Thread.sleep(45000);
            } catch (InterruptedException e) {
                return;
            }
            System.out.println("[hb] WATCHDOG: bootstrap exceeded 45s — HANG reproduced");
            System.out.flush();
            Runtime.getRuntime().halt(2);
        });
        watchdog.setDaemon(true);
        watchdog.start();

        // stage 1: raw DDL fixture through the same connection string
        try (Connection conn = DriverManager.getConnection(url, "SCOTT", "trixdb");
                Statement st = conn.createStatement()) {
            conn.setAutoCommit(false); // explicit: ojdbc defaults autocommit ON
            try {
                st.execute("DROP TABLE HB_PERSON");
                conn.commit();
            } catch (Exception ignored) {
                try {
                    conn.rollback();
                } catch (Exception ignored2) {
                    // table never existed — nothing to roll back
                }
            }
            st.execute("CREATE TABLE HB_PERSON (ID NUMBER PRIMARY KEY, NAME VARCHAR2(50))");
            conn.commit();
            System.out.println("[hb] fixture-ddl ok");
        }

        // stage 2: SessionFactory bootstrap with validate — heavy metadata usage
        Properties props = new Properties();
        props.put("hibernate.connection.url", url);
        props.put("hibernate.connection.username", "SCOTT");
        props.put("hibernate.connection.password", "trixdb");
        props.put("hibernate.connection.driver_class", "oracle.jdbc.OracleDriver");
        props.put("hibernate.dialect", "org.hibernate.dialect.Oracle10gDialect");
        props.put("hibernate.hbm2ddl.auto", "validate");
        props.put("hibernate.show_sql", "false");

        Configuration cfg = new Configuration();
        cfg.setProperties(props);
        cfg.addAnnotatedClass(Person.class);

        StandardServiceRegistryBuilder registryBuilder =
                new StandardServiceRegistryBuilder().applySettings(cfg.getProperties());

        SessionFactory factory = null;
        try {
            System.out.println("[hb] bootstrap begin");
            long t0 = System.currentTimeMillis();
            factory = cfg.buildSessionFactory(registryBuilder.build());
            System.out.println("[hb] bootstrap ok in " + (System.currentTimeMillis() - t0) + "ms");
        } catch (Throwable t) {
            System.out.println("[hb] bootstrap FAILED: " + t.getClass().getSimpleName()
                    + ": " + firstMeaningfulMessage(t));
            watchdog.interrupt();
            return;
        }

        // stage 3: persist + read through the Hibernate session
        try {
            org.hibernate.Session session = factory.openSession();
            session.beginTransaction();
            Person p = new Person();
            p.id = 1L;
            p.name = "ada";
            session.persist(p);
            Person p2 = new Person();
            p2.id = 2L;
            p2.name = "grace";
            session.persist(p2);
            session.getTransaction().commit();
            System.out.println("[hb] persist ok");

            session.beginTransaction();
            Person loaded = session.get(Person.class, 1L);
            session.getTransaction().commit();
            if (loaded != null && "ada".equals(loaded.name)) {
                System.out.println("[hb] readback ok name=" + loaded.name);
            } else {
                System.out.println("[hb] readback WRONG: " + (loaded == null ? "null" : loaded.name));
            }

            // HQL with restriction — exercises the SQL generation surface
            try {
                session.beginTransaction();
                java.util.List<?> found = session
                        .createQuery("from Person p where p.name like :pat", Person.class)
                        .setParameter("pat", "a%")
                        .getResultList();
                session.getTransaction().commit();
                System.out.println("[hb] hql-where rows=" + found.size());
            } catch (Throwable t) {
                session.getTransaction().rollback();
                System.out.println("[hb] hql-where FAILED: "
                        + t.getClass().getSimpleName() + ": " + firstMeaningfulMessage(t));
            }

            // pagination — the ROWNUM/offset emulation surface
            try {
                session.beginTransaction();
                java.util.List<?> page = session
                        .createQuery("from Person p order by p.id", Person.class)
                        .setFirstResult(1).setMaxResults(1)
                        .getResultList();
                session.getTransaction().commit();
                System.out.println("[hb] pagination rows=" + page.size()
                        + (page.size() == 1 ? " first-name=" + ((Person) page.get(0)).name : ""));
            } catch (Throwable t) {
                session.getTransaction().rollback();
                System.out.println("[hb] pagination FAILED: "
                        + t.getClass().getSimpleName() + ": " + firstMeaningfulMessage(t));
            }

            // update
            try {
                session.beginTransaction();
                Person upd = session.get(Person.class, 2L);
                upd.name = "hopper";
                session.merge(upd);
                session.getTransaction().commit();
                session.beginTransaction();
                Person check = session.get(Person.class, 2L);
                session.getTransaction().commit();
                System.out.println("[hb] update " + ("hopper".equals(check.name) ? "ok" : "WRONG " + check.name));
            } catch (Throwable t) {
                try { session.getTransaction().rollback(); } catch (Throwable ignored) {}
                System.out.println("[hb] update FAILED: "
                        + t.getClass().getSimpleName() + ": " + firstMeaningfulMessage(t));
            }

            // delete
            try {
                session.beginTransaction();
                Person del = session.get(Person.class, 2L);
                session.remove(del);
                session.getTransaction().commit();
                session.beginTransaction();
                Person gone = session.get(Person.class, 2L);
                session.getTransaction().commit();
                System.out.println("[hb] delete " + (gone == null ? "ok" : "WRONG still present"));
            } catch (Throwable t) {
                try { session.getTransaction().rollback(); } catch (Throwable ignored) {}
                System.out.println("[hb] delete FAILED: "
                        + t.getClass().getSimpleName() + ": " + firstMeaningfulMessage(t));
            }

            session.close();
        } catch (Throwable t) {
            System.out.println("[hb] session-work FAILED: " + t.getClass().getSimpleName()
                    + ": " + firstMeaningfulMessage(t));
        } finally {
            factory.close();
        }

        watchdog.interrupt();
        System.out.println("[hb] COMPLETE");
    }

    private static String firstMeaningfulMessage(Throwable t) {
        Throwable cur = t;
        while (cur.getCause() != null && cur.getCause() != cur) {
            cur = cur.getCause();
        }
        StringBuilder sb = new StringBuilder();
        sb.append(cur.getMessage());
        if (t != cur) {
            sb.append(" [outer: ").append(t.getMessage()).append(']');
        }
        return sb.toString();
    }
}

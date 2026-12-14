import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.Statement;
import java.util.List;
import java.util.Properties;

import javax.persistence.Column;
import javax.persistence.Entity;
import javax.persistence.GeneratedValue;
import javax.persistence.GenerationType;
import javax.persistence.Id;
import javax.persistence.SequenceGenerator;
import javax.persistence.Table;
import javax.persistence.ManyToOne;
import javax.persistence.OneToMany;
import javax.persistence.JoinColumn;
import javax.persistence.FetchType;
import javax.persistence.CascadeType;

import org.hibernate.SessionFactory;
import org.hibernate.boot.registry.StandardServiceRegistryBuilder;
import org.hibernate.cfg.Configuration;

/**
 * Hibernate frontier probe: sequence-generated ids and entity relationships.
 */
public class HbSeqProbe {

    @Entity(name = "Author")
    @Table(name = "HB_AUTHOR")
    public static class Author {
        @Id
        @GeneratedValue(strategy = GenerationType.SEQUENCE, generator = "author_seq")
        @SequenceGenerator(name = "author_seq", sequenceName = "HB_AUTHOR_SEQ", allocationSize = 1)
        @Column(name = "ID")
        public long id;

        @Column(name = "NAME")
        public String name;
    }

    @Entity(name = "Book")
    @Table(name = "HB_BOOK")
    public static class Book {
        @Id
        @GeneratedValue(strategy = GenerationType.SEQUENCE, generator = "book_seq")
        @SequenceGenerator(name = "book_seq", sequenceName = "HB_BOOK_SEQ", allocationSize = 1)
        @Column(name = "ID")
        public long id;

        @Column(name = "TITLE")
        public String title;

        @ManyToOne(fetch = FetchType.LAZY)
        @JoinColumn(name = "AUTHOR_ID")
        public Author author;
    }

    public static void main(String[] args) throws Exception {
        String url = args.length > 0 ? args[0] : "jdbc:oracle:thin:@127.0.0.1:15299/XE";

        Thread watchdog = new Thread(() -> {
            try { Thread.sleep(45000); } catch (InterruptedException e) { return; }
            System.out.println("[hbs] WATCHDOG: exceeded 45s — HANG");
            System.out.flush();
            Runtime.getRuntime().halt(2);
        });
        watchdog.setDaemon(true);
        watchdog.start();

        try (Connection conn = DriverManager.getConnection(url, System.getenv().getOrDefault("HBP_USER", "SCOTT"), System.getenv().getOrDefault("HBP_PASS", "trixdb"));
                Statement st = conn.createStatement()) {
            conn.setAutoCommit(false);
            for (String ddl : new String[] {
                    "DROP TABLE HB_BOOK", "DROP TABLE HB_AUTHOR",
                    "DROP SEQUENCE HB_AUTHOR_SEQ", "DROP SEQUENCE HB_BOOK_SEQ" }) {
                try { st.execute(ddl); conn.commit(); } catch (Exception e) { conn.rollback(); }
            }
            st.execute("CREATE SEQUENCE HB_AUTHOR_SEQ START WITH 1 INCREMENT BY 1");
            st.execute("CREATE SEQUENCE HB_BOOK_SEQ START WITH 1 INCREMENT BY 1");
            st.execute("CREATE TABLE HB_AUTHOR (ID NUMBER PRIMARY KEY, NAME VARCHAR2(50))");
            st.execute("CREATE TABLE HB_BOOK (ID NUMBER PRIMARY KEY, TITLE VARCHAR2(50), AUTHOR_ID NUMBER)");
            conn.commit();
            System.out.println("[hbs] fixture-ddl ok");
        } catch (Exception e) {
            System.out.println("[hbs] fixture error: " + e.getMessage().substring(0, Math.min(100, e.getMessage().length())));
        }

        Properties props = new Properties();
        props.put("hibernate.connection.url", url);
        props.put("hibernate.connection.username", System.getenv().getOrDefault("HBP_USER", "SCOTT"));
        props.put("hibernate.connection.password", System.getenv().getOrDefault("HBP_PASS", "trixdb"));
        props.put("hibernate.connection.driver_class", "oracle.jdbc.OracleDriver");
        props.put("hibernate.dialect", "org.hibernate.dialect.Oracle10gDialect");
        props.put("hibernate.hbm2ddl.auto", "validate");
        props.put("hibernate.show_sql", "true");

        try {
            Configuration cfg = new Configuration();
            cfg.addAnnotatedClass(Author.class);
            cfg.addAnnotatedClass(Book.class);
            cfg.setProperties(props);
            SessionFactory sf = cfg.buildSessionFactory(
                    new StandardServiceRegistryBuilder().applySettings(props).build());
            System.out.println("[hbs] bootstrap ok");

            org.hibernate.Session session = sf.openSession();
            try {
                // sequence-generated persist
                org.hibernate.Transaction tx = session.beginTransaction();
                Author a = new Author();
                a.name = "octavia";
                session.persist(a);
                tx.commit();
                System.out.println("[hbs] seq-persist ok id=" + a.id);

                // relationship persist
                tx = session.beginTransaction();
                Book b = new Book();
                b.title = "kindred";
                b.author = a;
                session.persist(b);
                tx.commit();
                System.out.println("[hbs] rel-persist ok id=" + b.id);

                // relationship traversal read
                session.clear();
                Book loaded = session.get(Book.class, b.id);
                String authorName = loaded.author != null ? loaded.author.name : "<null>";
                System.out.println("[hbs] rel-read author=" + authorName);

                // join query in HQL
                session.clear();
                List<?> rows = session.createQuery(
                        "select b.title from Book b join b.author a where a.name = 'octavia'")
                        .getResultList();
                System.out.println("[hbs] join-hql rows=" + rows.size() + " first=" + (rows.isEmpty() ? "<none>" : rows.get(0)));

                // eager fetch join: association materialized in one query
                session.clear();
                List<?> books = session.createQuery("select b from Book b join fetch b.author").getResultList();
                String eagerName = books.isEmpty() ? "<none>" : ((Book) books.get(0)).author.name;
                System.out.println("[hbs] fetch-join author=" + eagerName);

                // direct lazy initialization outside any residual reference
                session.clear();
                Book b2 = session.get(Book.class, b.id);
                Object initialized = org.hibernate.Hibernate.isInitialized(b2.author);
                org.hibernate.Hibernate.initialize(b2.author);
                System.out.println("[hbs] lazy-init author=" + b2.author.name + " wasInit=" + initialized);

                // completely fresh session: no residual references at all
                session.close();
                org.hibernate.Session fresh = sf.openSession();
                Book b3 = fresh.get(Book.class, b.id);
                System.out.println("[hbs] fresh book authorId=" + b3.author.id + " class=" + b3.author.getClass().getSimpleName());
                Object rawFk = fresh.createNativeQuery("select AUTHOR_ID from HB_BOOK where ID = " + b.id).getSingleResult();
                System.out.println("[hbs] raw fk=" + rawFk + " (" + (rawFk == null ? "null" : rawFk.getClass().getSimpleName()) + ")");
                String lazyName = b3.author.name;
                System.out.println("[hbs] fresh-lazy author=" + lazyName);
                fresh.close();
            } finally {
                session.close();
                sf.close();
            }
        } catch (Exception e) {
            String msg = String.valueOf(e.getMessage());
            Throwable cause = e.getCause();
            if (cause != null) msg += " | cause: " + cause.getMessage();
            System.out.println("[hbs] error: " + msg.substring(0, Math.min(180, msg.length())));
        }
        System.out.println("[hbs] COMPLETE");
        System.exit(0);
    }
}

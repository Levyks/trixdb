import jakarta.persistence.*;
import org.hibernate.SessionFactory;
import org.hibernate.cfg.Configuration;
import org.flywaydb.core.Flyway;
import java.nio.file.*;
import java.sql.*;
import java.util.*;

public class AppChecks {
    @Entity(name="Customer") @Table(name="app_customer")
    public static class Customer {
        @Id public Long id;
        public String name;
        public Customer() {}
        Customer(long id, String name) { this.id=id; this.name=name; }
    }
    @Entity(name="Purchase") @Table(name="app_purchase")
    public static class Purchase {
        @Id public Long id;
        @ManyToOne(optional=false) @JoinColumn(name="customer_id") public Customer customer;
        public String status;
        public Purchase() {}
        Purchase(long id, Customer c, String status) { this.id=id; customer=c; this.status=status; }
    }
    static void require(boolean value, String message) {
        if (!value) throw new AssertionError(message);
    }
    public static void main(String[] args) throws Exception {
        String dialect=args[0], url=args[1], user="scott", password="fixture-scott-pw";
        boolean oracle=dialect.equals("oracle");
        Path dir=Files.createTempDirectory("trix-app-migrations-");
        try {
            String num=oracle?"NUMBER(19)":"BIGINT", vc=oracle?"VARCHAR2":"VARCHAR";
            Files.writeString(dir.resolve("V1__initial.sql"),
                "CREATE TABLE app_customer (id "+num+" PRIMARY KEY, name "+vc+"(100) NOT NULL);\n"+
                "CREATE TABLE app_purchase (id "+num+" PRIMARY KEY, customer_id "+num+" NOT NULL, status "+vc+"(30) NOT NULL, FOREIGN KEY (customer_id) REFERENCES app_customer(id));\n"+
                "INSERT INTO app_customer (id,name) VALUES (1,'Alice');\n");
            if (args.length>2 && args[2].equals("orm-only")) {
                try(Connection c=DriverManager.getConnection(url,user,password); Statement st=c.createStatement()) {
                    st.execute("CREATE TABLE app_customer (id "+num+" PRIMARY KEY, name "+vc+"(100) NOT NULL)");
                    st.execute("CREATE TABLE app_purchase (id "+num+" PRIMARY KEY, customer_id "+num+" NOT NULL, status "+vc+"(30) NOT NULL, FOREIGN KEY (customer_id) REFERENCES app_customer(id))");
                    st.execute("INSERT INTO app_customer (id,name) VALUES (1,'Alice')");
                }
            } else {
            Flyway first=Flyway.configure().dataSource(url,user,password).locations("filesystem:"+dir).load();
            boolean baseline=args.length>2 && args[2].equals("baseline");
            if (baseline) {
                try(Connection c=DriverManager.getConnection(url,user,password); Statement st=c.createStatement()) {
                    for(String sql:Files.readString(dir.resolve("V1__initial.sql")).split(";")) {
                        if(!sql.isBlank()) st.execute(sql);
                    }
                }
                require(first.baseline().successfullyBaselined,"baseline marker");
            } else {
                require(first.migrate().migrationsExecuted==1,"initial migration");
            }
            Files.writeString(dir.resolve("V2__upgrade.sql"),
                "ALTER TABLE app_customer ADD tier "+vc+"(20);\nUPDATE app_customer SET tier='standard' WHERE id=1;\n");
            Flyway next=Flyway.configure().dataSource(url,user,password).locations("filesystem:"+dir).load();
            require(next.migrate().migrationsExecuted==1,"incremental migration");
            require(next.migrate().migrationsExecuted==0,"repeat migration");
            next.validate();
            require(next.info().applied().length==2,"history");
            try(Connection c=DriverManager.getConnection(url,user,password);
                Statement st=c.createStatement();
                ResultSet rs=st.executeQuery("SELECT tier FROM app_customer WHERE id=1")) {
                require(rs.next() && "standard".equals(rs.getString(1)),"preserved data");
                System.out.println(c.getMetaData().getDriverName()+" "+c.getMetaData().getDriverVersion());
            }
            }
            Configuration cfg=new Configuration().addAnnotatedClass(Customer.class).addAnnotatedClass(Purchase.class);
            cfg.setProperty("hibernate.connection.url",url);
            cfg.setProperty("hibernate.connection.username",user);
            cfg.setProperty("hibernate.connection.password",password);
            cfg.setProperty("hibernate.connection.driver_class",oracle?"oracle.jdbc.OracleDriver":"com.mysql.cj.jdbc.Driver");
            cfg.setProperty("hibernate.dialect",oracle?"org.hibernate.dialect.OracleDialect":"org.hibernate.dialect.MySQLDialect");
            cfg.setProperty("hibernate.show_sql","true");
            try(SessionFactory sf=cfg.buildSessionFactory()) {
                try(var s=sf.openSession()) {
                    var tx=s.beginTransaction();
                    Customer alice=s.find(Customer.class,1L);
                    Customer bob=new Customer(2,"Bob"); s.persist(bob);
                    s.persist(new Purchase(10,alice,"OPEN"));
                    s.persist(new Purchase(11,bob,"OPEN"));
                    s.persist(new Purchase(12,bob,"CLOSED"));
                    tx.commit();
                }
                try(var s=sf.openSession()) {
                    var tx=s.beginTransaction();
                    var rows=s.createQuery("select p from Purchase p join fetch p.customer where p.status = :status order by p.id",Purchase.class)
                        .setParameter("status","OPEN").setFirstResult(1).setMaxResults(1).getResultList();
                    require(rows.size()==1 && rows.get(0).id==11 && rows.get(0).customer.name.equals("Bob"),"joined page");
                    rows.get(0).status="PAID"; tx.commit();
                }
                try(var s=sf.openSession()) {
                    var tx=s.beginTransaction();
                    s.remove(s.find(Purchase.class,12L)); tx.commit();
                }
                try(var s=sf.openSession()) {
                    var tx=s.beginTransaction();
                    s.persist(new Customer(3,"RolledBack")); tx.rollback();
                }
                try(var s=sf.openSession()) {
                    require(s.find(Customer.class,3L)==null,"rollback");
                    require(s.find(Purchase.class,12L)==null,"delete");
                    require(s.find(Purchase.class,11L).status.equals("PAID"),"update");
                }
            }
            System.out.println("PASS "+dialect);
        } finally {
            try(var paths=Files.list(dir)) { for(Path p:paths.toList()) Files.delete(p); }
            Files.delete(dir);
        }
    }
}



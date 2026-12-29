# Java

TrixDB runs inside the JVM, with a JDBC driver of its own. It can also listen like a MySQL or an Oracle server from inside your test, so that code which uses their drivers doesn't change.

It needs Java 17 or newer, on Windows (x64, x86) or on Linux with glibc (x64, arm64). The native library is in the package. There is none for macOS yet.

```xml
<dependency>
    <groupId>com.levyks</groupId>
    <artifactId>trixdb-jdbc</artifactId>
    <version>0.2.4</version>
</dependency>
```

With Gradle: `implementation("com.levyks:trixdb-jdbc:0.2.4")`.

## JDBC

```java
import java.sql.DriverManager;

public class Shop {
    public static void main(String[] args) throws Exception {
        try (var connection = DriverManager.getConnection("jdbc:trixdb:mem:shop?dialect=mysql");
             var statement = connection.createStatement()) {
            statement.executeUpdate("CREATE TABLE products (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(40))");
            try (var insert = connection.prepareStatement("INSERT INTO products (name) VALUES (?)")) {
                insert.setString(1, "Tea");
                insert.executeUpdate();
            }
            try (var rows = statement.executeQuery("SELECT id, name FROM products")) {
                while (rows.next()) System.out.println(rows.getInt("id") + " " + rows.getString("name"));
            }
        }
    }
}
```

| Address | Database |
|---|---|
| `jdbc:trixdb:mem:shop?dialect=mysql` | In memory. Connections with the same name share it, as long as one of them is open |
| `jdbc:trixdb:mem:shop?dialect=oracle` | The same database, in Oracle's SQL |
| `jdbc:trixdb:file:./data/shop?dialect=mysql` | In a file |

## Tests that keep their driver

Your application uses Connector/J or Oracle's thin driver, and Testcontainers starts the server. This starts one in the same process instead:

```java
import io.trixdb.jdbc.TrixEmbeddedDatabase;
import java.sql.DriverManager;

public class SameDriver {
    public static void main(String[] args) throws Exception {
        try (var db = TrixEmbeddedDatabase.inMemory()) {
            db.ensureBootstrapAdmin("APP", "test");
            try (var mysql = db.serveMysql(); var oracle = db.serveOracle()) {
                var mysqlUrl = "jdbc:mysql://127.0.0.1:" + mysql.localAddress().getPort()
                    + "/app?sslMode=DISABLED";
                var oracleUrl = "jdbc:oracle:thin:@//127.0.0.1:" + oracle.localAddress().getPort() + "/TRIXDB";

                // What your application does, with its own drivers.
                try (var connection = DriverManager.getConnection(mysqlUrl, "APP", "test");
                     var statement = connection.createStatement()) {
                    statement.executeUpdate("CREATE TABLE orders (id INT PRIMARY KEY)");
                    statement.executeUpdate("INSERT INTO orders VALUES (42)");
                }
                try (var connection = DriverManager.getConnection(oracleUrl, "APP", "test");
                     var statement = connection.createStatement();
                     var rows = statement.executeQuery("SELECT id FROM orders WHERE ROWNUM = 1")) {
                    rows.next();
                    System.out.println("Oracle's driver reads what MySQL's wrote: " + rows.getInt(1));
                }
            }
        }
    }
}
```

The database `app` is the schema of the user `APP`, which is where Oracle's driver looks. Start only the one you need. In Spring, hand its address to the context with `@DynamicPropertySource`, as you do with a container.

## A copy for every test

Migrate once, and give each test a copy of the result:

```java
import io.trixdb.jdbc.TrixEmbeddedDatabase;
import io.trixdb.nativeffi.SqlDialect;

public class Copies {
    public static void main(String[] args) throws Exception {
        try (var migrated = TrixEmbeddedDatabase.inMemory();
             var source = migrated.dataSource(SqlDialect.MY_SQL)) {
            try (var connection = source.getConnection(); var statement = connection.createStatement()) {
                statement.executeUpdate("CREATE TABLE users (id INT PRIMARY KEY, name VARCHAR(40))");
                statement.executeUpdate("INSERT INTO users VALUES (1, 'Ana')");
            }
            try (var template = migrated.template()) {
                for (int test = 1; test <= 3; test++) {
                    try (var copy = template.fork();
                         var own = copy.dataSource(SqlDialect.MY_SQL);
                         var connection = own.getConnection();
                         var statement = connection.createStatement()) {
                        System.out.println("Test " + test + " deletes " + statement.executeUpdate("DELETE FROM users") + " user");
                    }
                }
            }
        }
    }
}
```

A copy can listen too, with `copy.serveMysql()`.

## Spring Boot and Hibernate

```properties
spring.datasource.url=jdbc:trixdb:mem:orders?dialect=mysql
spring.datasource.driver-class-name=io.trixdb.jdbc.TrixDriver
spring.jpa.database-platform=org.hibernate.dialect.MySQLDialect
```

For Oracle, use `dialect=oracle` and `org.hibernate.dialect.OracleDialect`. The repository tests an application with Spring Boot, HikariCP and Hibernate on both.

## Flyway

Flyway needs a small plugin to recognize a `jdbc:trixdb:` address. Add `com.levyks:trixdb-flyway:0.2.4`, which brings Flyway 12.11 with its MySQL and Oracle parsers. When you connect with the driver of MySQL or Oracle, you don't need it.

## Micronaut

`com.levyks:trixdb-micronaut:0.2.4` is for Micronaut 5 on Java 25. It runs your Flyway migrations and then starts the listeners you enable in the configuration. [Its page](../bindings/java/trixdb-micronaut/README.md) shows how.

## GraalVM

The driver works in a native image. [The notes](../bindings/java/GRAALVM.md) have the settings.

## On Windows

The native library needs the Microsoft Visual C++ runtime, which most computers have. If it doesn't load, install [the current one](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist).

# Java network listeners

`TrixEmbeddedDatabase` owns the embedded engine. Its MySQL and Oracle listeners
share that engine and its committed data. Each `TrixServer` is closeable and
reports its actual bound address. Closing the database stops its listeners
before closing the engine. `close()` stops at once and closes the
connections of its clients. `shutdown(Duration)` first gives them up to 30
seconds to finish, and reports statements that still run after it as
`SQLException`.

The no-argument methods bind to `127.0.0.1` on an available port. Supply a
resolved `InetSocketAddress` to choose another address or port. The Oracle
overload also accepts the service name; the default is `TRIXDB`. Both listeners
authenticate catalog users with `CREATE SESSION`. There is no default password.
`ensureBootstrapAdmin` creates a DBA for the supplied unquoted name if absent.
It leaves an existing user and password unchanged. Unquoted names fold to
uppercase, so this example uses `APP`. Provision narrower accounts through an
embedded owner session for production use.

```java
import io.trixdb.jdbc.TrixEmbeddedDatabase;
import io.trixdb.jdbc.TrixServer;

import java.net.InetSocketAddress;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.Statement;

public class Listeners {
    public static void main(String[] args) throws Exception {
        String password = System.getenv("TRIXDB_PASSWORD");
        try (TrixEmbeddedDatabase db = TrixEmbeddedDatabase.inMemory()) {
            db.ensureBootstrapAdmin("APP", password);
            try (TrixServer mysql = db.serveMysql();
                 TrixServer oracle = db.serveOracle(new InetSocketAddress("127.0.0.1", 0), "TRIXDB")) {
                String mysqlUrl = "jdbc:mysql://127.0.0.1:" + mysql.localAddress().getPort()
                        + "/app?sslMode=DISABLED";
                String oracleUrl = "jdbc:oracle:thin:@//127.0.0.1:"
                        + oracle.localAddress().getPort() + "/TRIXDB";
                try (Connection c = DriverManager.getConnection(mysqlUrl, "APP", password);
                     Statement s = c.createStatement()) {
                    s.executeUpdate("CREATE TABLE shared_example (id INT PRIMARY KEY)");
                    s.executeUpdate("INSERT INTO shared_example VALUES (42)");
                }
                try (Connection c = DriverManager.getConnection(oracleUrl, "APP", password);
                     Statement s = c.createStatement();
                     var rows = s.executeQuery("SELECT id FROM shared_example")) {
                    while (rows.next()) System.out.println(rows.getInt(1));
                }
            }
        }
    }
}
```

Install the MySQL Connector/J and Oracle JDBC thin drivers separately to connect
over the network. These are their JDBC URLs. The listeners use plaintext
transport. Keep them on loopback or use a secure tunnel. Explicit external binds
can expose database traffic and credentials to the network.

Use `TrixEmbeddedDatabase.open(path)` for a persistent database. The embedded
`dataSource(SqlDialect)` remains available while both listeners run.

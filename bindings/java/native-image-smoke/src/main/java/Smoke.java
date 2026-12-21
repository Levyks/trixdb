
import io.trixdb.jdbc.TrixEmbeddedDatabase;
import io.trixdb.jdbc.TrixServer;
import io.trixdb.nativeffi.SqlDialect;
import java.nio.file.Path;
import java.sql.*;
import org.flywaydb.core.Flyway;

public class Smoke {
  public static void main(String[] args) throws Exception {
    for (String path : new String[] {"native/windows-x86_64/trixdb_ffi_jni.dll", "native/windows-x86/trixdb_ffi_jni.dll", "native/linux-x86_64/libtrixdb_ffi_jni.so", "native/linux-aarch64/libtrixdb_ffi_jni.so"}) {
      System.out.println("resource " + path + " " + (Smoke.class.getClassLoader().getResource(path) != null));
    }
    try (Connection c = DriverManager.getConnection("jdbc:trixdb:mem:?dialect=mysql");
         Statement s = c.createStatement()) {
      s.executeUpdate("CREATE TABLE item (id INT PRIMARY KEY, name VARCHAR(40))");
      try (PreparedStatement p = c.prepareStatement("INSERT INTO item VALUES (?, ?)")) {
        p.setInt(1,42); p.setString(2,"answer"); p.executeUpdate();
      }
      try (ResultSet r = s.executeQuery("SELECT name FROM item WHERE id=42")) {
        if (!r.next() || !"answer".equals(r.getString(1))) throw new AssertionError("query");
      }
      try { s.executeQuery("SELECT * FROM missing_table"); throw new AssertionError("error expected"); }
      catch (SQLException expected) { System.out.println("SQL error: " + expected.getSQLState()); }
    }
    try (TrixEmbeddedDatabase db = TrixEmbeddedDatabase.open(Path.of(args[0]))) {
      db.ensureBootstrapAdmin("APP","smoke-password");
      try (TrixServer mysql = db.serveMysql(); TrixServer oracle = db.serveOracle();
           Connection c = db.dataSource(SqlDialect.MY_SQL).getConnection();
           Statement s = c.createStatement()) {
        System.out.println("listeners " + mysql.localAddress() + " " + oracle.localAddress());
        s.executeUpdate("CREATE TABLE persistent_item (id INT PRIMARY KEY)");
        s.executeUpdate("INSERT INTO persistent_item VALUES (42)");
      }
    }
    try (TrixEmbeddedDatabase db = TrixEmbeddedDatabase.open(Path.of(args[0]));
         Connection c = db.dataSource(SqlDialect.MY_SQL).getConnection();
         Statement s = c.createStatement();
         ResultSet r = s.executeQuery("SELECT id FROM persistent_item")) {
      if (!r.next() || r.getInt(1)!=42) throw new AssertionError("reopen");
    }
    Flyway.configure().dataSource("jdbc:trixdb:mem:flywaysmoke?dialect=mysql", "", "")
      .locations("filesystem:" + args[1]).load().migrate();
    System.out.println("SMOKE OK");
  }
}

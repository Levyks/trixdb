import java.sql.*;

public class CachedCrudProbe {
    static void check(boolean ok, String message) throws SQLException {
        if (!ok) throw new SQLException(message);
    }
    public static void main(String[] args) throws Exception {
        try (Connection c = DriverManager.getConnection("jdbc:oracle:thin:@//127.0.0.1:" + args[0] + "/" + args[1], args[2], args[3]);
             Statement s = c.createStatement()) {
            s.execute("CREATE TABLE cached_items (id NUMBER PRIMARY KEY, v NUMBER)");
            s.execute("INSERT INTO cached_items VALUES (1, 0)");
            s.execute("INSERT INTO cached_items VALUES (2, 0)");
            try (PreparedStatement a = c.prepareStatement("UPDATE cached_items SET v=? WHERE id=1");
                 PreparedStatement b = c.prepareStatement("UPDATE cached_items SET v=? WHERE id=2")) {
                a.setInt(1, 10);
                check(a.executeUpdate() == 1, "first update");
                b.setInt(1, 20);
                check(b.executeUpdate() == 1, "second update");
                try (ResultSet r = s.executeQuery("SELECT SUM(v) FROM cached_items")) {
                    check(r.next() && r.getInt(1) == 30, "initial values");
                }
                a.setInt(1, 11);
                check(a.executeUpdate() == 1, "first repeat");
                b.setInt(1, 22);
                check(b.executeUpdate() == 1, "second repeat");
                try (ResultSet r = s.executeQuery("SELECT id,v FROM cached_items ORDER BY id")) {
                    check(r.next() && r.getInt(1) == 1 && r.getInt(2) == 11, "row one");
                    check(r.next() && r.getInt(1) == 2 && r.getInt(2) == 22, "row two");
                    check(!r.next(), "extra row");
                }
            }
            System.out.println("CACHED_CRUD_OK");
        }
    }
}

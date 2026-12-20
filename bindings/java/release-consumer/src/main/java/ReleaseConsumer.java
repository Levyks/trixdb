import io.trixdb.nativeffi.TrixNative;
import java.sql.DriverManager;
import java.sql.ResultSet;

public final class ReleaseConsumer {
    public static void main(String[] args) throws Exception {
        if (TrixNative.abiVersion() != 3) throw new AssertionError("ABI");
        try (var connection = DriverManager.getConnection("jdbc:trixdb:mem:?dialect=mysql");
             var statement = connection.createStatement()) {
            statement.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY, v INT NOT NULL)");
            try (var insert = connection.prepareStatement("INSERT INTO t (id, v) VALUES (?, ?)")) {
                insert.setInt(1, 7);
                insert.setInt(2, 42);
                if (insert.executeUpdate() != 1) throw new AssertionError("insert");
            }
            try (var query = connection.prepareStatement("SELECT v FROM t WHERE id = ?")) {
                query.setInt(1, 7);
                try (ResultSet rows = query.executeQuery()) {
                    if (!rows.next() || rows.getInt(1) != 42 || rows.next())
                        throw new AssertionError("query");
                }
            }
        }
        System.out.println("TrixDB Maven consumer passed: " + System.getProperty("os.name")
                + "/" + System.getProperty("os.arch") + " ABI " + TrixNative.abiVersion());
    }
}

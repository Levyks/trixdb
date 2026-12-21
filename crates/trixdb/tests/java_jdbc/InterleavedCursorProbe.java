import java.sql.*;

public class InterleavedCursorProbe {
    static void check(boolean ok, String message) {
        if (!ok) throw new AssertionError(message);
    }

    public static void main(String[] args) throws Exception {
        String url = "jdbc:oracle:thin:@//127.0.0.1:" + args[0] + "/" + args[1];
        try (var connection = DriverManager.getConnection(url, args[2], args[3])) {
            try (var ddl = connection.createStatement()) {
                ddl.execute("CREATE TABLE interleave (id NUMBER PRIMARY KEY, v NUMBER)");
            }
            try (var insert = connection.prepareStatement("INSERT INTO interleave VALUES (?, ?)")) {
                for (int i = 0; i < 24; i++) {
                    insert.setInt(1, i);
                    insert.setInt(2, i);
                    check(insert.executeUpdate() == 1, "insert");
                }
            }
            String sql = "SELECT ID, V FROM INTERLEAVE WHERE ID >= ? AND ID < ? ORDER BY ID";
            try (var first = connection.prepareStatement(sql); var second = connection.prepareStatement(sql)) {
                first.setFetchSize(1);
                second.setFetchSize(10);
                first.setInt(1, 0); first.setInt(2, 12);
                second.setInt(1, 12); second.setInt(2, 24);
                try (var a = first.executeQuery()) {
                    check(a.next() && a.getInt(1) == 0, "first initial");
                    try (var b = second.executeQuery()) {
                        int x = 1, y = 0;
                        while (x < 12 || y < 12) {
                            if (y < 12) {
                                check(b.next() && b.getInt(1) == 12 + y && b.getInt(2) == 12 + y, "second " + y);
                                y++;
                            }
                            if (x < 12) {
                                check(a.next() && a.getInt(1) == x && a.getInt(2) == x, "first " + x);
                                x++;
                            }
                        }
                        check(!a.next() && !b.next(), "EOF");
                    }
                }
                for (var statement : new PreparedStatement[]{first, second, first, second}) {
                    int lo = statement == first ? 0 : 12;
                    statement.setInt(1, lo); statement.setInt(2, lo + 12);
                    int n = 0;
                    try (var rows = statement.executeQuery()) {
                        while (rows.next()) {
                            check(rows.getInt(1) == lo + n && rows.getInt(2) == lo + n, "reexecute " + n);
                            n++;
                        }
                    }
                    check(n == 12, "reexecute count " + n);
                }
            }
            try (var s = connection.createStatement(); var rows = s.executeQuery("SELECT 1 FROM DUAL")) {
                check(rows.next() && rows.getInt(1) == 1 && !rows.next(), "connection reuse");
            }
            System.out.println("INTERLEAVE_OK");
        }
    }
}

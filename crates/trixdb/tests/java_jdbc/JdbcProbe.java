import java.math.BigDecimal;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.Statement;
import java.sql.Timestamp;
import java.time.OffsetDateTime;

public class JdbcProbe {
    private static void require(boolean condition, String message) {
        if (!condition) {
            throw new IllegalStateException(message);
        }
    }

    public static void main(String[] args) throws Exception {
        if (args.length != 3) {
            throw new IllegalArgumentException("usage: JdbcProbe <port> <user> <password>");
        }
        String url = "jdbc:oracle:thin:@//127.0.0.1:" + args[0] + "/TRIXDB";
        try (Connection conn = DriverManager.getConnection(url, args[1], args[2])) {
            conn.setAutoCommit(false);
            try (Statement stmt = conn.createStatement();
                 ResultSet rs = stmt.executeQuery("SELECT 1 FROM DUAL")) {
                require(rs.next(), "SELECT 1 returned no rows");
                require(rs.getInt(1) == 1, "SELECT 1 returned wrong value");
            }

            try (Statement stmt = conn.createStatement()) {
                stmt.execute("CREATE TABLE jdbc_wire (id NUMBER PRIMARY KEY, name VARCHAR2(100), amount NUMBER(10,2), ts TIMESTAMP)");
            }
            try (PreparedStatement insert = conn.prepareStatement(
                    "INSERT INTO jdbc_wire VALUES (?, ?, ?, ?)")) {
                insert.setInt(1, 7);
                insert.setString(2, "jdbc");
                insert.setBigDecimal(3, new BigDecimal("1234.56"));
                insert.setTimestamp(4, Timestamp.valueOf("2024-02-29 13:14:15"));
                require(insert.executeUpdate() == 1, "insert count mismatch");
            }
            conn.commit();

            try (PreparedStatement select = conn.prepareStatement(
                    "SELECT name, amount, ts FROM jdbc_wire WHERE id = ?")) {
                select.setInt(1, 7);
                try (ResultSet rs = select.executeQuery()) {
                    require(rs.next(), "inserted row missing");
                    require("jdbc".equals(rs.getString(1)), "name mismatch");
                    require(new BigDecimal("1234.56").compareTo(rs.getBigDecimal(2)) == 0,
                            "decimal mismatch: " + rs.getBigDecimal(2));
                    require(Timestamp.valueOf("2024-02-29 13:14:15").equals(rs.getTimestamp(3)),
                            "timestamp mismatch: " + rs.getTimestamp(3));
                }
            }

            try (Statement stmt = conn.createStatement()) {
                stmt.execute("CREATE VIEW jdbc_wire_view (view_id, view_name) AS SELECT id, name FROM jdbc_wire");
            }
            try (PreparedStatement select = conn.prepareStatement(
                    "SELECT view_name FROM jdbc_wire_view WHERE view_id = ?")) {
                select.setInt(1, 7);
                try (ResultSet rs = select.executeQuery()) {
                    require(rs.next(), "view row missing");
                    require("jdbc".equals(rs.getString(1)), "view value mismatch");
                }
            }

            try (PreparedStatement update = conn.prepareStatement(
                    "UPDATE jdbc_wire SET name = ? WHERE id = ?")) {
                update.setString(1, "rolled-back");
                update.setInt(2, 7);
                require(update.executeUpdate() == 1, "update count mismatch");
            }
            conn.rollback();
            try (Statement stmt = conn.createStatement();
                 ResultSet rs = stmt.executeQuery("SELECT name FROM jdbc_wire WHERE id = 7")) {
                require(rs.next(), "rollback verification row missing");
                require("jdbc".equals(rs.getString(1)), "rollback did not restore value");
            }

            exactTypes(conn);

            System.out.println("JDBC_OK");
        }
    }

    /** 38-digit NUMBER and zone-aware timestamps, decoded by the driver. */
    private static void exactTypes(Connection conn) throws Exception {
        try (Statement stmt = conn.createStatement()) {
            stmt.execute("CREATE TABLE jdbc_exact (id NUMBER PRIMARY KEY, n NUMBER, z TIMESTAMP(6) WITH TIME ZONE)");
        }
        BigDecimal[] numbers = {
            new BigDecimal("12345678901234567890.123456789012345678"),
            new BigDecimal("-99999999999999999999999999999999999999"),
            new BigDecimal("1E-130"),
        };
        OffsetDateTime[] instants = {
            OffsetDateTime.parse("2024-03-01T12:00:00.555555+05:30"),
            OffsetDateTime.parse("2024-03-01T23:30:00-03:30"),
            OffsetDateTime.parse("1969-12-31T23:59:59Z"),
        };
        try (PreparedStatement insert = conn.prepareStatement("INSERT INTO jdbc_exact VALUES (?, ?, ?)")) {
            for (int i = 0; i < numbers.length; i++) {
                insert.setInt(1, i);
                insert.setBigDecimal(2, numbers[i]);
                insert.setObject(3, instants[i]);
                require(insert.executeUpdate() == 1, "exact insert count mismatch");
            }
        }
        try (Statement stmt = conn.createStatement();
             ResultSet rs = stmt.executeQuery("SELECT id, n, z FROM jdbc_exact ORDER BY id")) {
            for (int i = 0; i < numbers.length; i++) {
                require(rs.next(), "exact row missing");
                require(numbers[i].compareTo(rs.getBigDecimal(2)) == 0,
                        "NUMBER mismatch: " + rs.getBigDecimal(2));
                OffsetDateTime z = rs.getObject(3, OffsetDateTime.class);
                require(instants[i].equals(z), "TIMESTAMPTZ mismatch: " + z);
            }
        }
        conn.commit();
    }
}

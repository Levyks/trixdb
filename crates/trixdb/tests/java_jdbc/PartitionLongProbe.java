import java.sql.*;

public class PartitionLongProbe {
    public static void main(String[] args) throws Exception {
        String url = "jdbc:oracle:thin:@//127.0.0.1:" + args[0] + "/" + args[1];
        try (Connection conn = DriverManager.getConnection(url, args[2], args[3]);
             Statement stmt = conn.createStatement()) {
            try { stmt.execute("DROP TABLE partition_long_probe"); } catch (SQLException absent) { }
            stmt.execute("CREATE TABLE partition_long_probe (id NUMBER) PARTITION BY RANGE (id) (PARTITION p1 VALUES LESS THAN (100), PARTITION p2 VALUES LESS THAN (MAXVALUE))");
            try (ResultSet rs = stmt.executeQuery("SELECT partition_name, high_value FROM user_tab_partitions WHERE table_name = 'PARTITION_LONG_PROBE' ORDER BY partition_position")) {
                ResultSetMetaData meta = rs.getMetaData();
                System.out.println("HIGH_VALUE " + meta.getColumnType(2) + " " + meta.getColumnTypeName(2));
                if (meta.getColumnType(2) != Types.LONGVARCHAR) throw new IllegalStateException("HIGH_VALUE type");
                int count = 0;
                while (rs.next()) {
                    String name = rs.getString(1);
                    String value = rs.getString(2);
                    System.out.println(name + "=" + value);
                    if (!(count == 0 ? "P1" : "P2").equals(name) ||
                        !(count == 0 ? "100" : "MAXVALUE").equals(value)) {
                        throw new IllegalStateException("unexpected partition " + name + "=" + value);
                    }
                    count++;
                }
                if (count != 2) throw new IllegalStateException("row count " + count);
            } finally {
                try { stmt.execute("DROP TABLE partition_long_probe"); } catch (SQLException cleanup) { System.err.println("cleanup: " + cleanup); }
            }
            System.out.println("PARTITION_LONG_OK");
        }
    }
}

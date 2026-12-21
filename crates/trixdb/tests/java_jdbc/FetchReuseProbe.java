import java.sql.*;
import java.time.LocalDateTime;
import java.util.LinkedHashSet;
import java.util.Random;

public class FetchReuseProbe {
    private static final LocalDateTime START = LocalDateTime.of(2026, 11, 1, 0, 0);

    public static void main(String[] args) throws Exception {
        String url = "jdbc:oracle:thin:@//127.0.0.1:" + args[0] + "/" + args[1];
        try (var connection = DriverManager.getConnection(url, args[2], args[3])) {
            try (var ddl = connection.createStatement()) {
                ddl.execute("CREATE TABLE fetch_reuse (data_id VARCHAR2(20), tv DATE, fa NUMBER, fa_interval NUMBER, PRIMARY KEY (data_id, tv))");
                ddl.execute("CREATE VIEW fetch_reuse_view AS SELECT data_id, CAST(tv AS DATE) AS tv, fa, fa_interval FROM fetch_reuse");
            }
            // Alternating bind lengths can make ojdbc execute a cached cursor
            // without prefetching. Every result must still be fetched in full.
            var random = new Random(7);
            int[][] cases = new int[51][2];
            var distinct = new LinkedHashSet<Integer>();
            for (var c : cases) {
                c[0] = random.nextInt(50);
                c[1] = random.nextInt(6);
                distinct.add(c[0] * 6 + c[1]);
            }
            connection.setAutoCommit(false);
            try (var insert = connection.prepareStatement("INSERT INTO fetch_reuse VALUES (?, ?, ?, ?)")) {
                for (int key : distinct) {
                    int meter = key / 6, day = key % 6;
                    for (int row = 0; row < 12; row++) {
                        insert.setString(1, "B" + meter);
                        insert.setTimestamp(2, Timestamp.valueOf(START.plusDays(day).plusMinutes(row * 15L)));
                        insert.setInt(3, row);
                        insert.setInt(4, row + 1);
                        if (insert.executeUpdate() != 1) throw new AssertionError("insert count");
                    }
                }
            }
            connection.commit();
            try (var select = connection.prepareStatement(
                    "SELECT TV, FA, FA_INTERVAL FROM fetch_reuse_view WHERE DATA_ID = ? AND TV BETWEEN ? AND ?")) {
                select.setFetchSize(10);
                for (var c : cases) {
                    select.setString(1, "B" + c[0]);
                    var from = START.plusDays(c[1]);
                    select.setTimestamp(2, Timestamp.valueOf(from));
                    select.setTimestamp(3, Timestamp.valueOf(from.plusDays(1)));
                    boolean[] seen = new boolean[12];
                    int count = 0;
                    try (var rows = select.executeQuery()) {
                        while (rows.next()) {
                            int row = rows.getInt(2);
                            if (row < 0 || row >= 12 || seen[row] || rows.getInt(3) != row + 1
                                    || !rows.getTimestamp(1).toLocalDateTime().equals(from.plusMinutes(row * 15L))) {
                                throw new AssertionError("invalid row " + row);
                            }
                            seen[row] = true;
                            count++;
                        }
                    }
                    if (count != 12) throw new AssertionError("row count " + count);
                }
            }
            try (var statement = connection.createStatement(); var rows = statement.executeQuery("SELECT 1 FROM DUAL")) {
                if (!rows.next() || rows.getInt(1) != 1 || rows.next()) throw new AssertionError("connection reuse");
            }
            System.out.println("FETCH_REUSE_OK");
        }
    }
}

import java.sql.*;

/**
 * Mid-fetch error delivery: trixdb evaluates lazily, so errors in per-row
 * expressions surface during fetch continuation, not at execute time. This
 * is the prime ojdbc hang candidate.
 */
public class MidFetchErr {
    public static void main(String[] args) throws Exception {
        Class.forName("oracle.jdbc.OracleDriver");
        try (Connection conn = DriverManager.getConnection(args[0], "scott", "trixdb")) {
            conn.setAutoCommit(false);
            Statement st = conn.createStatement();
            try { st.execute("DROP TABLE mf PURGE"); } catch (SQLException ignore) {}
            st.execute("CREATE TABLE mf (id NUMBER PRIMARY KEY, n NUMBER)");
            for (int i = 0; i < 20; i++) st.execute("INSERT INTO mf (id, n) VALUES (" + i + ", " + (i % 3) + ")");
            conn.commit();

            String[] probes = {
                // per-row arithmetic error: division by zero on some rows
                "SELECT id, 10 / MOD(id, 2) FROM mf ORDER BY id",
                // per-row conversion error: varchar content converted per row
                "SELECT id, TO_NUMBER(CASE WHEN id = 5 THEN 'abc' ELSE '1' END) FROM mf ORDER BY id",
                // large result forcing multiple fetches
                "SELECT a.id, b.id FROM mf a, mf b, mf c ORDER BY a.id, b.id LIMIT 200",
            };
            int idx = 0;
            for (String sql : probes) {
                idx++;
                System.out.println("[case" + idx + "] " + sql.substring(0, Math.min(60, sql.length())));
                long t0 = System.currentTimeMillis();
                int rows = 0;
                try (ResultSet rs = st.executeQuery(sql)) {
                    while (rs.next()) { rows++; rs.getObject(1); }
                    System.out.println("  completed rows=" + rows + " in " + (System.currentTimeMillis() - t0) + "ms");
                } catch (SQLException e) {
                    System.out.println("  error after rows=" + rows + " in " + (System.currentTimeMillis() - t0)
                        + "ms: code=" + e.getErrorCode() + " " + e.getMessage().replaceAll("\s+"," ").substring(0, Math.min(90, e.getMessage().length())));
                }
                // reuse check
                try (ResultSet rs = st.executeQuery("SELECT 1 FROM DUAL")) {
                    rs.next();
                    System.out.println("  reuse-ok");
                } catch (SQLException e) {
                    System.out.println("  !! REUSE FAILED " + e.getMessage());
                }
            }
        }
        System.out.println("[midfetch] COMPLETE");
    }
}

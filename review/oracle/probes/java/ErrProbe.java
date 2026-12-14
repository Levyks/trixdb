import java.sql.*;

/**
 * Error-path reproduction probe: connect with a real ojdbc thin driver,
 * execute deliberately invalid SQL, and observe whether error delivery
 * completes or hangs. After the error, verify the connection is reusable.
 * Exits nonzero with diagnostics on any failure; hangs are caught by the
 * external timeout wrapper (goal rule).
 */
public class ErrProbe {
    public static void main(String[] args) throws Exception {
        String url = args[0]; // jdbc:oracle:thin:@//host:port/TRIXDB
        Class.forName("oracle.jdbc.OracleDriver");
        System.out.println("[probe] connecting: " + url);
        long t0 = System.currentTimeMillis();
        try (Connection conn = DriverManager.getConnection(url, "scott", "trixdb")) {
            System.out.println("[probe] connected in " + (System.currentTimeMillis() - t0) + "ms");

            // 1. valid baseline
            try (Statement st = conn.createStatement();
                 ResultSet rs = st.executeQuery("SELECT 1 FROM DUAL")) {
                while (rs.next()) System.out.println("[probe] baseline row: " + rs.getObject(1));
            }

            // 2. deliberately invalid SQL — the hang candidate
            t0 = System.currentTimeMillis();
            try (Statement st = conn.createStatement()) {
                st.executeQuery("SELECT THIS_IS_NOT_VALID SYNTAX !!!");
                System.out.println("[probe] UNEXPECTED: invalid sql succeeded");
            } catch (SQLException e) {
                System.out.println("[probe] error delivered in " + (System.currentTimeMillis() - t0)
                    + "ms: code=" + e.getErrorCode() + " sqlstate=" + e.getSQLState()
                    + " msg=" + e.getMessage());
            }

            // 3. missing table error
            t0 = System.currentTimeMillis();
            try (Statement st = conn.createStatement()) {
                st.executeQuery("SELECT * FROM NO_SUCH_TABLE_XYZ");
                System.out.println("[probe] UNEXPECTED: missing table succeeded");
            } catch (SQLException e) {
                System.out.println("[probe] missing-table error delivered in " + (System.currentTimeMillis() - t0)
                    + "ms: code=" + e.getErrorCode() + " msg=" + e.getMessage());
            }

            // 4. connection reuse after errors — mandatory per goal
            t0 = System.currentTimeMillis();
            try (Statement st = conn.createStatement();
                 ResultSet rs = st.executeQuery("SELECT 2 FROM DUAL")) {
                while (rs.next()) System.out.println("[probe] post-error row: " + rs.getObject(1)
                    + " in " + (System.currentTimeMillis() - t0) + "ms");
            }
        }
        System.out.println("[probe] COMPLETE");
    }
}

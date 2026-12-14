import java.sql.*;

/** Long-SQL fragmentation probe: pad a trivial query to increasing lengths
 *  and through different execution shapes (plain Statement vs PreparedStatement
 *  with binds) to find where frame reassembly breaks. */
public class LenProbe {
    public static void main(String[] args) throws Exception {
        Class.forName("oracle.jdbc.OracleDriver");
        try (Connection conn = DriverManager.getConnection(args[0], "scott", "trixdb")) {
            int[] sizes = {500, 2000, 4000, 8000, 16000, 32000};
            for (int target : sizes) {
                StringBuilder sb = new StringBuilder("SELECT 1 FROM DUAL /*");
                while (sb.length() < target) sb.append("0123456789abcdef");
                sb.append("*/");
                String sql = sb.toString();

                // shape 1: plain statement
                long t0 = System.currentTimeMillis();
                try (Statement st = conn.createStatement();
                     ResultSet rs = st.executeQuery(sql)) {
                    rs.next();
                    System.out.println("[len " + target + "] plain ok in " + (System.currentTimeMillis() - t0) + "ms");
                } catch (SQLException e) {
                    System.out.println("[len " + target + "] plain ERROR in " + (System.currentTimeMillis() - t0) + "ms: "
                        + e.getErrorCode() + " " + e.getMessage().replaceAll("\s+", " ").substring(0, Math.min(80, e.getMessage().length())));
                }
                // shape 2: prepared with a bind
                String sqlB = sql.replace("SELECT 1", "SELECT 1+?");
                t0 = System.currentTimeMillis();
                try (PreparedStatement ps = conn.prepareStatement(sqlB)) {
                    ps.setInt(1, 1);
                    ResultSet rs = ps.executeQuery();
                    rs.next();
                    System.out.println("[len " + target + "] prepared+bind ok in " + (System.currentTimeMillis() - t0) + "ms");
                } catch (SQLException e) {
                    System.out.println("[len " + target + "] prepared+bind ERROR in " + (System.currentTimeMillis() - t0) + "ms: "
                        + e.getErrorCode() + " " + e.getMessage().replaceAll("\s+", " ").substring(0, Math.min(80, e.getMessage().length())));
                }
            }
        }
        System.out.println("[lenprobe] COMPLETE");
    }
}

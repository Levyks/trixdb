import java.sql.*;
public class NoopBlockProbe {
    public static void main(String[] args) throws Exception {
        String user = System.getenv().getOrDefault("HBP_USER", "SCOTT");
        String pass = System.getenv().getOrDefault("HBP_PASS", "trixdb");
        try (Connection conn = DriverManager.getConnection(args[0], user, pass)) {
            conn.setAutoCommit(false);
            PreparedStatement ps = conn.prepareStatement("begin null; end;");
            ps.executeUpdate();
            System.out.println("[nb] noop-block ok");
            PreparedStatement ps2 = conn.prepareStatement("begin DBMS_STATS.GATHER_TABLE_STATS(?, ?); end;");
            ps2.setString(1, "SCOTT"); ps2.setString(2, "MP");
            try { ps2.executeUpdate(); System.out.println("[nb] dbms_stats ok"); }
            catch (SQLException e) { System.out.println("[nb] dbms_stats err: " + e.getMessage().split("\n")[0]); }
        }
        System.out.println("[nb] COMPLETE");
    }
}

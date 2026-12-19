import java.sql.*;

public class CrudProcedureProbe {
    static void check(boolean ok, String message) throws SQLException {
        if (!ok) throw new SQLException(message);
    }
    static void put(Connection c, int id) throws SQLException {
        try (CallableStatement p = c.prepareCall("{call put_item(?,?,?)}")) {
            p.setInt(1, id);
            p.setInt(2, 40);
            p.registerOutParameter(3, Types.NUMERIC);
            p.execute();
            check(p.getInt(3) == 41, "out");
        }
    }
    public static void main(String[] args) throws Exception {
        try (Connection c = DriverManager.getConnection("jdbc:oracle:thin:@//127.0.0.1:" + args[0] + "/" + args[1], args[2], args[3]);
             Statement s = c.createStatement()) {
            s.execute("CREATE TABLE proc_items (id NUMBER PRIMARY KEY, v NUMBER)");
            s.execute("CREATE PROCEDURE put_item(p_id IN NUMBER, p_v IN NUMBER, p_result OUT NUMBER) IS BEGIN INSERT INTO proc_items VALUES (p_id, p_v); p_result := p_v + 1; END;");
            c.setAutoCommit(false);
            try (CallableStatement p = c.prepareCall("{call put_item(?,?,?)}")) {
            p.setInt(1, 1);
            p.setInt(2, 40);
            p.registerOutParameter(3, Types.NUMERIC);
            p.execute();
            check(p.getInt(3) == 41, "first out");
            c.rollback();
            try (ResultSet r = s.executeQuery("SELECT COUNT(*) FROM proc_items")) {
                check(r.next() && r.getInt(1) == 0, "rollback");
            }
            p.execute();
            check(p.getInt(3) == 41, "repeated out");
            c.commit();
            boolean failed = false;
            try { p.execute(); } catch (SQLException expected) { failed = true; }
            check(failed, "duplicate must fail");
            c.rollback();
            p.setInt(1, 2);
            p.execute();
            check(p.getInt(3) == 41, "recovered out");
            c.commit();
            try (ResultSet r = s.executeQuery("SELECT SUM(v) FROM proc_items")) {
                check(r.next() && r.getInt(1) == 80, "committed values");
            }
            }
            System.out.println("PROCEDURE_OK");
        }
    }
}

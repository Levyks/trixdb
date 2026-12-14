import java.sql.*;
import oracle.jdbc.OracleTypes;

/** SYS_REFCURSOR wire-mechanism probe: simple anonymous blocks whose inner
 *  SQL is fully supported, isolating the refcursor out-bind + re-execute
 *  fetch path from dictionary/SQL-surface coverage. */
public class RcProbe {
    public static void main(String[] args) throws Exception {
        Class.forName("oracle.jdbc.OracleDriver");
        try (Connection conn = DriverManager.getConnection(args[0], "scott", "trixdb")) {
            conn.setAutoCommit(false);
            Statement st = conn.createStatement();
            try { st.execute("CREATE TABLE rcp (id NUMBER PRIMARY KEY, v VARCHAR2(50))"); } catch (SQLException ignore) {}
            try { st.execute("INSERT INTO rcp VALUES (1, 'one')"); } catch (SQLException ignore) {}
            try { st.execute("INSERT INTO rcp VALUES (2, 'two')"); } catch (SQLException ignore) {}
            try { st.execute("INSERT INTO rcp VALUES (3, 'three')"); } catch (SQLException ignore) {}
            conn.commit();

            // case 1: minimal refcursor block over DUAL
            probe(conn, "dual-cursor",
                "declare x SYS_REFCURSOR; begin open x for select 1 as a from dual; :1 := x; end;",
                null);
            // case 2: refcursor over a real table with multiple rows (fetch continuation)
            probe(conn, "table-cursor",
                "declare x SYS_REFCURSOR; begin open x for select id, v from rcp order by id; :1 := x; end;",
                null);
            // case 3: scalar inputs substituted into the cursor query
            probe(conn, "input-scalars",
                "declare lo varchar2(256) := null; x SYS_REFCURSOR; begin lo := :1; open x for select id, v from rcp where v = lo; :2 := x; end;",
                new String[]{"two"});
        }
        System.out.println("[rc] COMPLETE");
    }

    static void probe(Connection conn, String name, String sql, String[] inputs) {
        System.out.println("[rc-case] " + name);
        long t0 = System.currentTimeMillis();
        try (CallableStatement cs = conn.prepareCall(sql)) {
            int outIdx = inputs == null ? 1 : 2;
            if (inputs != null) cs.setString(1, inputs[0]);
            cs.registerOutParameter(outIdx, OracleTypes.CURSOR);
            cs.execute();
            try (ResultSet rs = (ResultSet) cs.getObject(outIdx)) {
                int rows = 0;
                StringBuilder first = new StringBuilder();
                while (rs.next()) {
                    rows++;
                    if (rows == 1) {
                        for (int c = 1; c <= rs.getMetaData().getColumnCount(); c++)
                            first.append(rs.getMetaData().getColumnName(c)).append("=").append(rs.getObject(c)).append(" ");
                    }
                }
                System.out.println("  ok rows=" + rows + " in " + (System.currentTimeMillis() - t0) + "ms first: " + first);
            }
        } catch (SQLException e) {
            String m = e.getMessage() == null ? "" : e.getMessage().replaceAll("\s+", " ");
            System.out.println("  error in " + (System.currentTimeMillis() - t0) + "ms: code=" + e.getErrorCode() + " " + m.substring(0, Math.min(120, m.length())));
        }
        // connection reuse after every case
        try (Statement st2 = conn.createStatement();
             ResultSet rs2 = st2.executeQuery("SELECT 1 FROM DUAL")) { rs2.next(); System.out.println("  reuse-ok"); }
        catch (SQLException e) { System.out.println("  !! REUSE FAILED"); }
    }
}

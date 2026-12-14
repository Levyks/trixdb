import java.sql.*;

/** DatabaseMetaData probe: the Hibernate startup introspection surface. */
public class MetaProbe {
    public static void main(String[] args) throws Exception {
        Class.forName("oracle.jdbc.OracleDriver");
        try (Connection conn = DriverManager.getConnection(args[0], "scott", "trixdb")) {
            conn.setAutoCommit(false);
            Statement st = conn.createStatement();
            try { st.execute("CREATE TABLE mp (id NUMBER PRIMARY KEY, v VARCHAR2(50), n NUMBER(10,2), ts TIMESTAMP)"); } catch (SQLException ignore) {}
            conn.commit();

            DatabaseMetaData md = conn.getMetaData();
            System.out.println("[meta] product=" + md.getDatabaseProductName() + " version=" + md.getDatabaseProductVersion());

            String[][] calls = {
                {"getSchemas", ""},
                {"getTables", ""},
                {"getColumns", ""},
                {"getPrimaryKeys", ""},
                {"getIndexInfo", ""},
                {"getTypeInfo", ""},
                {"getImportedKeys", ""},
                {"getExportedKeys", ""},
                {"getBestRowIdentifier", ""},
                {"getVersionColumns", ""},
                {"getTablePrivileges", ""},
                {"getProcedures", ""},
            };
            int i = 0;
            for (String[] c : calls) {
                i++;
                String name = c[0];
                System.out.println("[meta-case] " + name);
                long t0 = System.currentTimeMillis();
                try {
                    ResultSet rs;
                    switch (name) {
                        case "getSchemas": rs = md.getSchemas(); break;
                        case "getTables": rs = md.getTables(null, "SCOTT", "%", new String[]{"TABLE"}); break;
                        case "getColumns": rs = md.getColumns(null, "SCOTT", "MP", "%"); break;
                        case "getPrimaryKeys": rs = md.getPrimaryKeys(null, "SCOTT", "MP"); break;
                        case "getIndexInfo": rs = md.getIndexInfo(null, "SCOTT", "MP", false, false); break;
                        case "getTypeInfo": rs = md.getTypeInfo(); break;
                        case "getImportedKeys": rs = md.getImportedKeys(null, "SCOTT", "MP"); break;
                        case "getExportedKeys": rs = md.getExportedKeys(null, "SCOTT", "MP"); break;
                        case "getBestRowIdentifier": rs = md.getBestRowIdentifier(null, "SCOTT", "MP", 0, false); break;
                        case "getVersionColumns": rs = md.getVersionColumns(null, "SCOTT", "MP"); break;
                        case "getTablePrivileges": rs = md.getTablePrivileges(null, "SCOTT", "MP"); break;
                        default: rs = md.getProcedures(null, "SCOTT", "%"); break;
                    }
                    int rows = 0;
                    StringBuilder first = new StringBuilder();
                    while (rs.next() && rows < 50) {
                        rows++;
                        if (rows == 1) {
                            for (int c2 = 1; c2 <= Math.min(rs.getMetaData().getColumnCount(), 5); c2++)
                                first.append(rs.getMetaData().getColumnName(c2)).append("=").append(rs.getObject(c2)).append(" ");
                        }
                    }
                    System.out.println("  ok rows=" + rows + " in " + (System.currentTimeMillis() - t0) + "ms first: " + first);
                } catch (SQLException e) {
                    System.out.println("  error in " + (System.currentTimeMillis() - t0) + "ms: code=" + e.getErrorCode() + " " + e.getMessage().replaceAll("\s+"," ").substring(0, Math.min(100, e.getMessage().length())));
                }
                // reuse after each
                try (ResultSet rs2 = st.executeQuery("SELECT 1 FROM DUAL")) { rs2.next(); System.out.println("  reuse-ok"); }
                catch (SQLException e) { System.out.println("  !! REUSE FAILED"); }
            }
        }
        System.out.println("[meta] COMPLETE");
    }
}

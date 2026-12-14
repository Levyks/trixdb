import java.sql.*;

/** Simulates Hibernate 5.5 schema-validate metadata steps with exact binds. */
public class SimHb {
    public static void main(String[] args) throws Exception {
        String url = args.length > 0 ? args[0] : "jdbc:oracle:thin:@127.0.0.1:15299/XE";
        try (Connection conn = DriverManager.getConnection(url, "SCOTT", "trixdb")) {
            DatabaseMetaData md = conn.getMetaData();

            try (Statement st = conn.createStatement();
                 ResultSet rs = st.executeQuery("SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM DUAL")) {
                if (rs.next()) System.out.println("[sim] current_schema='" + rs.getString(1) + "'");
                else System.out.println("[sim] current_schema query: no rows");
            } catch (SQLException e) {
                System.out.println("[sim] current_schema ERROR: " + e.getMessage());
            }

            System.out.println("[sim] user=" + md.getUserName());

            String[] schemas = { null, "SCOTT", "scott" };
            for (String schema : schemas) {
                try (ResultSet rs = md.getTables(null, schema, "HB_PERSON", new String[]{"TABLE"})) {
                    int n = 0;
                    StringBuilder first = new StringBuilder();
                    while (rs.next()) {
                        n++;
                        if (first.length() == 0) first.append(rs.getString("TABLE_SCHEM")).append('.')
                            .append(rs.getString("TABLE_NAME")).append('/').append(rs.getString("TABLE_TYPE"));
                    }
                    System.out.println("[sim] getTables schema=" + schema + " rows=" + n + " " + first);
                } catch (SQLException e) {
                    System.out.println("[sim] getTables schema=" + schema + " ERROR: " + e.getMessage());
                }
            }

            try (ResultSet rs = md.getColumns(null, "SCOTT", "HB_PERSON", null)) {
                int n = 0;
                while (rs.next()) n++;
                System.out.println("[sim] getColumns rows=" + n);
            } catch (SQLException e) {
                System.out.println("[sim] getColumns ERROR: " + e.getMessage());
            }
        }
        System.out.println("[sim] COMPLETE");
    }
}

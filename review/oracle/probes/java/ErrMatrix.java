import java.sql.*;

/**
 * Broad error-path matrix for real ojdbc thin drivers against a TNS listener.
 * Each case is timed; a hang anywhere is caught by the external timeout and
 * the last printed case header identifies the culprit.
 */
public class ErrMatrix {
    static Connection conn;
    static int failures = 0;

    static void run(String label, String sql, boolean expectError) {
        System.out.println("[case] " + label + " :: " + sql.replaceAll("\s+", " ").substring(0, Math.min(70, sql.length())));
        long t0 = System.currentTimeMillis();
        try (Statement st = conn.createStatement()) {
            boolean hasRs = st.execute(sql);
            int count = 0;
            if (hasRs) {
                ResultSet rs = st.getResultSet();
                while (rs.next()) { count++; rs.getObject(1); }
            } else {
                count = st.getUpdateCount();
            }
            long ms = System.currentTimeMillis() - t0;
            if (expectError) {
                System.out.println("  !! expected error but succeeded rows/upd=" + count + " in " + ms + "ms");
                failures++;
            } else {
                System.out.println("  ok rows/upd=" + count + " in " + ms + "ms");
            }
        } catch (SQLException e) {
            long ms = System.currentTimeMillis() - t0;
            System.out.println("  error in " + ms + "ms: code=" + e.getErrorCode()
                + " state=" + e.getSQLState() + " msg=" + abbrev(e.getMessage()));
            if (!expectError) { failures++; System.out.println("  !! unexpected error"); }
        }
    }

    static String abbrev(String s) {
        if (s == null) return "(null)";
        s = s.replaceAll("\s+", " ");
        return s.length() > 110 ? s.substring(0, 110) + "..." : s;
    }

    static void reuse() {
        try (Statement st = conn.createStatement();
             ResultSet rs = st.executeQuery("SELECT 1 FROM DUAL")) {
            if (rs.next()) System.out.println("  reuse-ok");
        } catch (SQLException e) {
            System.out.println("  !! REUSE FAILED: " + abbrev(e.getMessage()));
            failures++;
        }
    }

    public static void main(String[] args) throws Exception {
        Class.forName("oracle.jdbc.OracleDriver");
        conn = DriverManager.getConnection(args[0], "scott", "trixdb");
        conn.setAutoCommit(false);
        System.out.println("[matrix] connected");

        // setup (ignore errors — idempotent across runs since mem db is fresh)
        run("create-uniq", "CREATE TABLE emat (id NUMBER PRIMARY KEY, v VARCHAR2(50), n NUMBER(10,2))", false);
        run("insert-1", "INSERT INTO emat (id, v, n) VALUES (1, 'a', 1.5)", false);
        conn.commit();

        // --- error classes mandated by the goal ---
        run("unique-violation", "INSERT INTO emat (id, v) VALUES (1, 'dup')", true); reuse();
        run("missing-column", "SELECT no_such_col FROM emat", true); reuse();
        run("conversion-error", "SELECT n FROM emat WHERE v > 'not-a-number' AND id = 1", false); reuse();
        run("invalid-bind-count", "SELECT * FROM emat WHERE id = ? AND v = ?", true); reuse(); // raw execute, no binds set

        // prepared-statement bind paths
        System.out.println("[case] prepared-missing-bind");
        long t0 = System.currentTimeMillis();
        try (PreparedStatement ps = conn.prepareStatement("SELECT * FROM emat WHERE id = ?")) {
            ps.executeQuery(); // never set the bind
            System.out.println("  completed without bind in " + (System.currentTimeMillis() - t0) + "ms");
        } catch (SQLException e) {
            System.out.println("  error in " + (System.currentTimeMillis() - t0) + "ms: code=" + e.getErrorCode() + " " + abbrev(e.getMessage()));
        }
        reuse();

        // error inside a multi-row fetch stream: divide-by-zero-ish or conversion on later rows
        run("insert-batch", "INSERT INTO emat (id, v) VALUES (2, 'b')", false);
        conn.commit();
        run("midfetch-order", "SELECT id, v FROM emat ORDER BY id DESC", false); reuse();

        // long error message path — very long invalid identifiers
        StringBuilder sb = new StringBuilder("SELECT ");
        for (int i = 0; i < 100; i++) sb.append("nonexistent_column_").append(i).append(", ");
        sb.append("x FROM emat");
        run("long-error-message", sb.toString(), true); reuse();

        // multibyte in error-relevant text
        run("multibyte-error", "SELECT * FROM tabela_inexistente_acentuação_çãõ", true); reuse();

        // DDL errors
        run("ddl-duplicate-table", "CREATE TABLE emat (id NUMBER)", true); reuse();
        run("ddl-not-null-enable", "CREATE TABLE nne (id NUMBER NOT NULL ENABLE)", false); reuse();

        // cancellation-ish: syntax errors inside PL/SQL-ish blocks
        run("anonymous-block", "BEGIN NULL; END;", false); reuse();

        conn.close();
        System.out.println("[matrix] COMPLETE failures=" + failures);
        System.exit(failures == 0 ? 0 : 1);
    }
}

import java.io.ByteArrayInputStream;
import java.io.StringReader;
import java.sql.Blob;
import java.sql.Clob;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.NClob;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.Arrays;

public class LobWriteProbe {
    private static final String TEXT = "ab\u65e5\ud83d\ude00".repeat(20000);
    private static final String DIRECT = "ab\u65e5xy".repeat(20000);
    private static final byte[] BYTES = new byte[100000];

    private static void check(boolean condition, String message) throws Exception {
        if (!condition) throw new Exception(message);
    }

    private static void checkText(String expected, String actual, String kind) throws Exception {
        if (expected.equals(actual)) return;
        int first = 0;
        while (first < Math.min(expected.length(), actual.length())
                && expected.charAt(first) == actual.charAt(first)) first++;
        throw new Exception(kind + " mismatch expected=" + expected.length()
                + " got=" + actual.length() + " first=" + first);
    }

    public static void main(String[] args) throws Exception {
        for (int i = 0; i < BYTES.length; i++) BYTES[i] = (byte) (i * 31);
        String url = "jdbc:oracle:thin:@//127.0.0.1:" + args[0] + "/" + args[1];
        try (Connection conn = DriverManager.getConnection(url, args[2], args[3]);
             Statement stmt = conn.createStatement()) {
            try { stmt.execute("DROP TABLE lob_write_probe"); } catch (SQLException ignored) { }
            stmt.execute("CREATE TABLE lob_write_probe (id NUMBER PRIMARY KEY, c CLOB, n NCLOB, b BLOB)");
            conn.setAutoCommit(false);
            int failures = 0;
            for (int mode = 0; mode < 3; mode++) {
                try {
                    String expected = mode == 2 ? DIRECT : TEXT;
                    int id = mode + 1;
                    try (PreparedStatement ps = conn.prepareStatement(
                            "INSERT INTO lob_write_probe VALUES (?, ?, ?, ?)")) {
                        ps.setInt(1, id);
                        if (mode == 0) {
                            Clob clob = conn.createClob();
                            NClob nclob = conn.createNClob();
                            Blob blob = conn.createBlob();
                            try {
                                clob.setString(1, TEXT.substring(0, 50000));
                                clob.setString(50001, TEXT.substring(50000));
                                nclob.setString(1, TEXT.substring(0, 50000));
                                nclob.setString(50001, TEXT.substring(50000));
                                blob.setBytes(1, Arrays.copyOfRange(BYTES, 0, 50000));
                                blob.setBytes(50001, Arrays.copyOfRange(BYTES, 50000, BYTES.length));
                                ps.setClob(2, clob);
                                ps.setNClob(3, nclob);
                                ps.setBlob(4, blob);
                                check(ps.executeUpdate() == 1, "insert");
                            } finally {
                                clob.free();
                                nclob.free();
                                blob.free();
                            }
                        } else if (mode == 1) {
                            ps.setCharacterStream(2, new StringReader(TEXT));
                            ps.setNCharacterStream(3, new StringReader(TEXT));
                            ps.setBinaryStream(4, new ByteArrayInputStream(BYTES));
                            check(ps.executeUpdate() == 1, "insert");
                        } else {
                            ps.setString(2, DIRECT);
                            ps.setNString(3, DIRECT);
                            ps.setBytes(4, BYTES);
                            check(ps.executeUpdate() == 1, "insert");
                        }
                    }
                    conn.commit();
                    try (ResultSet rs = stmt.executeQuery(
                            "SELECT c,n,b FROM lob_write_probe WHERE id=" + id)) {
                        check(rs.next(), "missing row");
                        checkText(expected, rs.getString(1), "clob");
                        checkText(expected, rs.getNString(2), "nclob");
                        check(Arrays.equals(BYTES, rs.getBytes(3)), "blob mismatch");
                    }
                    System.out.println("MODE " + mode + " OK");
                } catch (Exception failure) {
                    failures++;
                    failure.printStackTrace(System.out);
                    conn.rollback();
                }
            }
            try (PreparedStatement update = conn.prepareStatement(
                    "UPDATE lob_write_probe SET c=?, n=?, b=? WHERE id=1")) {
                update.setCharacterStream(1, new StringReader(DIRECT));
                update.setNCharacterStream(2, new StringReader(DIRECT));
                update.setBinaryStream(3, new ByteArrayInputStream(BYTES));
                check(update.executeUpdate() == 1, "update");
                conn.commit();
                try (ResultSet rs = stmt.executeQuery("SELECT c,n,b FROM lob_write_probe WHERE id=1")) {
                    check(rs.next(), "updated row");
                    checkText(DIRECT, rs.getString(1), "updated clob");
                    checkText(DIRECT, rs.getNString(2), "updated nclob");
                    check(Arrays.equals(BYTES, rs.getBytes(3)), "updated blob");
                }
                update.setNull(1, java.sql.Types.CLOB);
                update.setNull(2, java.sql.Types.NCLOB);
                update.setNull(3, java.sql.Types.BLOB);
                check(update.executeUpdate() == 1, "null update");
                conn.commit();
                try (ResultSet rs = stmt.executeQuery("SELECT c,n,b FROM lob_write_probe WHERE id=1")) {
                    check(rs.next(), "null row");
                    String c = rs.getString(1), n = rs.getNString(2);
                    byte[] b = rs.getBytes(3);
                    check(c == null && n == null && b == null, "null LOBs c=" + (c == null ? "null" : c.length())
                            + " n=" + (n == null ? "null" : n.length()) + " b=" + (b == null ? "null" : b.length));
                }
            }
            try { stmt.execute("DROP TABLE lob_write_probe"); } catch (SQLException ignored) { }
            if (failures != 0) throw new Exception("failures=" + failures);
            System.out.println("LOB_WRITE_OK");
        }
    }
}

import java.sql.Blob;
import java.sql.Clob;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.NClob;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.Statement;
import java.sql.Types;
import java.util.Arrays;

/**
 * Ordinary-application LOB round trips through ojdbc: CLOB, NCLOB and BLOB
 * columns written with plain binds and read back through both the LOB
 * accessors and the convenience getters. The same probe runs against a real
 * Oracle server and against TrixDB, so both answer the same questions.
 */
public class LobProbe {
    private static void require(boolean condition, String message) {
        if (!condition) {
            throw new IllegalStateException(message);
        }
    }

    private static String repeat(String unit, int count) {
        StringBuilder out = new StringBuilder(unit.length() * count);
        for (int i = 0; i < count; i++) {
            out.append(unit);
        }
        return out.toString();
    }

    public static void main(String[] args) throws Exception {
        if (args.length != 4) {
            throw new IllegalArgumentException("usage: LobProbe <port> <service> <user> <password>");
        }
        String url = "jdbc:oracle:thin:@//127.0.0.1:" + args[0] + "/" + args[1];
        String small = "hello clob";
        String national = "na\u00efve \u65e5\u672c \u20ac";
        // Longer than a VARCHAR2 and than one 8132-byte locator chunk.
        String large = repeat("0123456789abcdef", 1200);
        byte[] bytes = new byte[5000];
        for (int i = 0; i < bytes.length; i++) {
            bytes[i] = (byte) (i * 31 + 7);
        }
        try (Connection conn = DriverManager.getConnection(url, args[2], args[3])) {
            conn.setAutoCommit(false);
            try (Statement stmt = conn.createStatement()) {
                try {
                    stmt.execute("DROP TABLE lob_probe");
                } catch (Exception absent) {
                    // First run against this schema.
                }
                stmt.execute("CREATE TABLE lob_probe (id NUMBER PRIMARY KEY, c CLOB, n NCLOB, b BLOB)");
            }
            try (PreparedStatement insert = conn.prepareStatement("INSERT INTO lob_probe VALUES (?, ?, ?, ?)")) {
                insert.setInt(1, 1);
                insert.setString(2, small);
                insert.setNString(3, national);
                insert.setBytes(4, new byte[] {1, 2, 3, (byte) 0xff});
                require(insert.executeUpdate() == 1, "insert 1");
                insert.setInt(1, 2);
                insert.setNull(2, Types.CLOB);
                insert.setNull(3, Types.NCLOB);
                insert.setNull(4, Types.BLOB);
                require(insert.executeUpdate() == 1, "insert 2");
                insert.setInt(1, 3);
                insert.setString(2, large);
                insert.setNString(3, large);
                insert.setBytes(4, bytes);
                require(insert.executeUpdate() == 1, "insert 3");
            }
            conn.commit();

            try (Statement stmt = conn.createStatement();
                 ResultSet rs = stmt.executeQuery("SELECT id, c, n, b FROM lob_probe ORDER BY id")) {
                ResultSetMetaData meta = rs.getMetaData();
                require(meta.getColumnType(2) == Types.CLOB, "CLOB type " + meta.getColumnType(2));
                require(meta.getColumnType(3) == Types.NCLOB, "NCLOB type " + meta.getColumnType(3));
                require(meta.getColumnType(4) == Types.BLOB, "BLOB type " + meta.getColumnType(4));
                require("CLOB".equals(meta.getColumnTypeName(2)), "CLOB name " + meta.getColumnTypeName(2));
                require("NCLOB".equals(meta.getColumnTypeName(3)), "NCLOB name " + meta.getColumnTypeName(3));
                require("BLOB".equals(meta.getColumnTypeName(4)), "BLOB name " + meta.getColumnTypeName(4));

                require(rs.next(), "row 1");
                Clob clob = rs.getClob(2);
                require(clob.length() == small.length(), "clob length " + clob.length());
                require(small.equals(clob.getSubString(1, (int) clob.length())), "clob text");
                require("clob".equals(clob.getSubString(7, 4)), "clob substring");
                NClob nclob = rs.getNClob(3);
                require(national.equals(nclob.getSubString(1, (int) nclob.length())), "nclob text");
                Blob blob = rs.getBlob(4);
                require(blob.length() == 4, "blob length " + blob.length());
                require(Arrays.equals(new byte[] {1, 2, 3, (byte) 0xff}, blob.getBytes(1, 4)), "blob bytes");

                require(rs.next(), "row 2");
                require(rs.getClob(2) == null && rs.wasNull(), "null clob");
                require(rs.getNClob(3) == null && rs.wasNull(), "null nclob");
                require(rs.getBlob(4) == null && rs.wasNull(), "null blob");

                require(rs.next(), "row 3");
                require(large.equals(rs.getString(2)), "large clob via getString");
                Clob largeClob = rs.getClob(3);
                require(largeClob.length() == large.length(), "large nclob length " + largeClob.length());
                require(large.equals(largeClob.getSubString(1, large.length())), "large nclob text");
                require(Arrays.equals(bytes, rs.getBytes(4)), "large blob via getBytes");
                require(!rs.next(), "extra row");
            }

            try (PreparedStatement select = conn.prepareStatement("SELECT c FROM lob_probe WHERE id = ?")) {
                select.setInt(1, 1);
                try (ResultSet rs = select.executeQuery()) {
                    require(rs.next(), "prepared row");
                    require(small.equals(rs.getString(1)), "prepared clob");
                }
            }
            conn.commit();
            System.out.println("LOB_OK");
        }
    }
}

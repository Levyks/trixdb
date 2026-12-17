package io.trixdb.jdbc;

import javax.sql.rowset.serial.SerialBlob;
import javax.sql.rowset.serial.SerialClob;
import java.sql.Blob;
import java.sql.Clob;
import java.sql.NClob;
import java.sql.SQLException;

/**
 * Materialized LOB values backed by the JDK rowset serial implementations.
 *
 * <p>TrixDB currently returns complete VALUES to the JDBC driver, so CLOB and
 * BLOB views are bounded materialized snapshots rather than chunked native
 * streams. They carry explicit ownership ({@code free()}) and never claim
 * server-side locator support.</p>
 */
final class TrixLobSupport {
    private TrixLobSupport() {}

    static Clob clob(String text) throws SQLException {
        return new SerialClob(text.toCharArray());
    }

    static NClob nclob(String text) throws SQLException {
        return new SerialClobNClob(text.toCharArray());
    }

    static Blob blob(byte[] bytes) throws SQLException {
        return new SerialBlob(bytes);
    }

    static Clob emptyClob() throws SQLException {
        return new SerialClob(new char[0]);
    }

    static NClob emptyNClob() throws SQLException {
        return new SerialClobNClob(new char[0]);
    }

    static Blob emptyBlob() throws SQLException {
        return new SerialBlob(new byte[0]);
    }

    private static final class SerialClobNClob extends SerialClob implements NClob {
        SerialClobNClob(char[] data) throws SQLException {
            super(data);
        }
    }
}

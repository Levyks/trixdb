import io.trixdb.nativeffi.FfiParam;
import io.trixdb.nativeffi.FfiValue;
import io.trixdb.nativeffi.RowBatch;
import io.trixdb.nativeffi.SessionOptions;
import io.trixdb.nativeffi.SqlDialect;
import io.trixdb.nativeffi.TrixCursor;
import io.trixdb.nativeffi.TrixDatabase;
import io.trixdb.nativeffi.TrixExecution;
import io.trixdb.nativeffi.TrixNative;
import io.trixdb.nativeffi.TrixPrepared;
import io.trixdb.nativeffi.TrixSession;

import java.sql.Blob;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.Statement;
import java.util.List;
import java.util.Optional;

/**
 * Engine request #5 (chunked LOB streaming) reproducer.
 *
 * <p>Shows that a 5 MiB LONGBLOB is returned whole by one bounded fetch even
 * with a 4 KiB byte budget, and JDBC materializes a full SerialBlob snapshot.
 * Run with:
 *   bindings/requests/b2-chunked-lob/run.ps1
 */
public final class ChunkedLobProbe {
    private static final int PAYLOAD_BYTES = 5 * 1024 * 1024;

    public static void main(String[] args) throws Exception {
        byte[] payload = new byte[PAYLOAD_BYTES];
        for (int i = 0; i < payload.length; i++) {
            payload[i] = (byte) (i * 31);
        }

        try (TrixDatabase db = TrixNative.openInMemory();
             TrixSession session = db.connect(new SessionOptions(
                     SqlDialect.MY_SQL, Optional.empty(), Optional.empty(),
                     Optional.of(true), false, Optional.empty(), Optional.empty()))) {
            TrixExecution ddl = session.execute(
                    "CREATE TABLE lob_probe (id BIGINT PRIMARY KEY, payload LONGBLOB)", List.of());
            ddl.close();
            TrixPrepared insert = session.prepare("INSERT INTO lob_probe VALUES (?, ?)");
            session.executePrepared(insert, List.of(
                    new FfiParam(new FfiValue.Int64(1), Optional.empty()),
                    new FfiParam(new FfiValue.Bytes(payload), Optional.empty())));
            insert.close();
            TrixPrepared query = session.prepare("SELECT payload FROM lob_probe WHERE id = ?");
            TrixCursor cursor = session.queryPrepared(query,
                    List.of(new FfiParam(new FfiValue.Int64(1), Optional.empty())));
            RowBatch batch = cursor.fetch(1, 4096);
            long returnedBytes = -1;
            if (!batch.rows().isEmpty()) {
                FfiValue v = batch.rows().get(0).values().get(0);
                if (v instanceof FfiValue.Bytes bytes) {
                    returnedBytes = bytes.value.length;
                }
            }
            System.out.println("ffi_fetch_max_bytes=4096 rows=" + batch.rows().size()
                    + " batch_bytes=" + batch.bytes()
                    + " value_bytes=" + returnedBytes
                    + " eof=" + batch.eof());
            cursor.closeChecked();
            cursor.close();
            query.close();
        }

        String url = "jdbc:trixdb:mem:lob-probe-jdbc?dialect=mysql";
        try (Connection connection = DriverManager.getConnection(url);
             Statement statement = connection.createStatement()) {
            statement.execute("CREATE TABLE lob_probe (id BIGINT PRIMARY KEY, payload LONGBLOB)");
            try (PreparedStatement insert = connection.prepareStatement(
                    "INSERT INTO lob_probe VALUES (?, ?)")) {
                insert.setLong(1, 1L);
                insert.setBytes(2, payload);
                insert.executeUpdate();
            }
            try (PreparedStatement select = connection.prepareStatement(
                    "SELECT payload FROM lob_probe WHERE id = ?")) {
                select.setFetchSize(1);
                select.setLong(1, 1L);
                try (ResultSet rs = select.executeQuery()) {
                    if (!rs.next()) {
                        throw new AssertionError("missing row");
                    }
                    Blob blob = rs.getBlob(1);
                    System.out.println("jdbc_blob_class=" + blob.getClass().getName()
                            + " blob_length=" + blob.length()
                            + " fetchSize=1");
                    blob.free();
                }
            }
        }
        System.out.println("observation=no chunked LOB reader/handle API; full value is materialized per row");
    }
}

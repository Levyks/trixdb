package io.trixdb.jdbc;

import io.trixdb.nativeffi.SqlDialect;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.EnumSource;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.Reader;
import java.io.StringReader;
import java.nio.charset.StandardCharsets;
import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.Statement;
import java.sql.Types;
import java.util.UUID;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

class B2ObligationsTest {
    @AfterEach
    void cleanup() {
        TrixDatabaseRegistry.defaultRegistry().closeAll();
    }

    private static String url(SqlDialect dialect) {
        return "jdbc:trixdb:mem:oblig-" + UUID.randomUUID() + "?dialect="
                + (dialect == SqlDialect.ORACLE ? "oracle" : "mysql") + "&keepAlive=true";
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void callableStatementsOutBindsAndMultipleResultsStayExplicitlyUnsupported(
            SqlDialect dialect) throws Exception {
        try (Connection connection = DriverManager.getConnection(url(dialect))) {
            DatabaseMetaData meta = connection.getMetaData();
            assertFalse(meta.supportsStoredProcedures());
            assertFalse(meta.supportsStoredFunctionsUsingCallSyntax());
            assertFalse(meta.supportsMultipleResultSets());
            SQLFeatureNotSupportedException error = assertThrows(
                    SQLFeatureNotSupportedException.class,
                    () -> connection.prepareCall("{call anything()}"));
            assertEquals("0A000", error.getSQLState());
            assertTrue(error.getMessage().contains("CallableStatement"));

            try (Statement statement = connection.createStatement()) {
                assertTrue(statement.execute(dialect == SqlDialect.ORACLE ? "SELECT 1 FROM DUAL" : "SELECT 1"));
                try (ResultSet rs = statement.getResultSet()) {
                    assertTrue(rs.next());
                    assertEquals(1, rs.getInt(1));
                }
                assertFalse(statement.getMoreResults());
                assertFalse(statement.getMoreResults(Statement.CLOSE_ALL_RESULTS));
            }
        }
    }

    @Test
    void lobStreamsUseBoundedMaterializedSnapshots() throws Exception {
        try (Connection connection = DriverManager.getConnection(url(SqlDialect.MY_SQL));
             Statement statement = connection.createStatement()) {
            statement.execute("CREATE TABLE lob_streams (id BIGINT PRIMARY KEY, body VARBINARY(4096), text VARCHAR(4096))");
            byte[] bytes = new byte[2048];
            for (int i = 0; i < bytes.length; i++) {
                bytes[i] = (byte) (i * 31);
            }
            String text = "streamed-text-".repeat(100);
            try (PreparedStatement insert = connection.prepareStatement(
                    "INSERT INTO lob_streams VALUES (?, ?, ?)")) {
                insert.setLong(1, 1L);
                insert.setBinaryStream(2, new ByteArrayInputStream(bytes), bytes.length);
                insert.setCharacterStream(3, new StringReader(text), text.length());
                assertEquals(1, insert.executeUpdate());
            }
            try (ResultSet rs = statement.executeQuery("SELECT body, text FROM lob_streams WHERE id = 1")) {
                assertTrue(rs.next());
                try (var binary = rs.getBinaryStream(1);
                     var chars = rs.getCharacterStream(2)) {
                    assertNotNull(binary);
                    assertNotNull(chars);
                    assertArrayEquals(bytes, binary.readAllBytes());
                    assertEquals(text, readAll(chars));
                }
                assertTrue(rs.getObject(1) instanceof byte[]);
                assertEquals(text, rs.getString(2));
            }
        }
    }

    @Test
    void uuidUsesNativeJdbcTypeAndPreservesAllBits() throws Exception {
        UUID value = UUID.fromString("fecd780c-baba-1026-a564-5b8c656024db");
        try (Connection connection = DriverManager.getConnection(url(SqlDialect.MY_SQL));
             Statement statement = connection.createStatement()) {
            statement.execute("CREATE TABLE jdbc_uuid (id BIGINT PRIMARY KEY, value_uuid UUID)");
            try (PreparedStatement insert = connection.prepareStatement("INSERT INTO jdbc_uuid VALUES (?, ?)")) {
                insert.setLong(1, 1);
                insert.setObject(2, value, Types.OTHER);
                assertEquals(1, insert.executeUpdate());
                insert.setLong(1, 2);
                insert.setNull(2, Types.OTHER);
                assertEquals(1, insert.executeUpdate());
            }
            try (PreparedStatement match = connection.prepareStatement(
                    "SELECT id FROM jdbc_uuid WHERE value_uuid = ?")) {
                match.setObject(1, value);
                try (ResultSet rs = match.executeQuery()) {
                    assertTrue(rs.next());
                    assertEquals(1, rs.getLong(1));
                    assertFalse(rs.next());
                }
            }
            try (ResultSet rs = statement.executeQuery("SELECT value_uuid FROM jdbc_uuid ORDER BY id")) {
                assertEquals(Types.OTHER, rs.getMetaData().getColumnType(1));
                assertEquals("UUID", rs.getMetaData().getColumnTypeName(1));
                assertEquals(UUID.class.getName(), rs.getMetaData().getColumnClassName(1));
                assertTrue(rs.next());
                assertEquals(value, rs.getObject(1));
                assertEquals(value, rs.getObject(1, UUID.class));
                assertEquals(value.toString(), rs.getString(1));
                assertTrue(rs.next());
                assertNull(rs.getObject(1, UUID.class));
                assertTrue(rs.wasNull());
            }
        }
    }

    @ParameterizedTest
    @EnumSource(SqlDialect.class)
    void largeLobTransfersAreLazyAndRowScoped(SqlDialect dialect) throws Exception {
        byte[] bytes = new byte[5 * 1024 * 1024];
        for (int i = 0; i < bytes.length; i++) {
            bytes[i] = (byte) (i * 31);
        }
        String tail = "\uD83D\uDE00\u00E1";
        String text = ("x".repeat(65535) + tail).repeat(3);
        try (Connection connection = DriverManager.getConnection(url(dialect));
             Statement statement = connection.createStatement()) {
            String columns = dialect == SqlDialect.ORACLE ? "body BLOB, note CLOB" : "body LONGBLOB, note LONGTEXT";
            statement.execute("CREATE TABLE large_lobs (id INT PRIMARY KEY, " + columns + ")");
            try (PreparedStatement insert = connection.prepareStatement("INSERT INTO large_lobs VALUES (?, ?, ?)")) {
                insert.setInt(1, 1);
                insert.setBytes(2, bytes);
                insert.setString(3, text);
                assertEquals(1, insert.executeUpdate());
                insert.setInt(1, 2);
                insert.setNull(2, Types.BLOB);
                insert.setNull(3, Types.CLOB);
                assertEquals(1, insert.executeUpdate());
            }
            TrixTransportMetrics.reset();
            TrixTransportMetrics.enable();
            try (ResultSet rs = statement.executeQuery("SELECT body, note FROM large_lobs ORDER BY id")) {
                assertTrue(rs.next());
                var afterFetch = TrixTransportMetrics.snapshot();
                assertTrue(afterFetch.fetchedEngineBytes() < bytes.length);
                var blob = rs.getBlob(1);
                var clob = rs.getClob(2);
                assertEquals(bytes.length, blob.length());
                try (var binary = blob.getBinaryStream(); var chars = clob.getCharacterStream()) {
                    assertEquals(afterFetch.nativeCalls(), TrixTransportMetrics.snapshot().nativeCalls());
                    assertArrayEquals(bytes, binary.readAllBytes());
                    assertEquals(text, readAll(chars));
                }
                assertTrue(TrixTransportMetrics.snapshot().nativeCalls() - afterFetch.nativeCalls() >= 80);
                assertEquals(text.length(), clob.length());
                assertEquals(tail, clob.getSubString(65536, 3));
                assertArrayEquals(new byte[] {bytes[65535], bytes[65536]}, blob.getBytes(65536, 2));
                try (var abandoned = blob.getBinaryStream(); var rowReader = rs.getCharacterStream(2)) {
                    assertEquals(0, abandoned.read());
                    assertEquals('x', rowReader.read());
                    blob.free();
                    assertThrows(SQLException.class, blob::length);
                    assertThrows(IOException.class, () -> abandoned.read());
                    assertTrue(rs.next());
                    assertThrows(IOException.class, () -> rowReader.read());
                    assertThrows(SQLException.class, clob::length);
                    assertNull(rs.getBlob(1));
                    assertTrue(rs.wasNull());
                }
            } finally {
                TrixTransportMetrics.disable();
            }
        }
    }

    private static String readAll(Reader reader) throws Exception {
        StringBuilder builder = new StringBuilder();
        char[] buffer = new char[256];
        int read;
        while ((read = reader.read(buffer)) >= 0) {
            builder.append(buffer, 0, read);
        }
        return builder.toString();
    }
}

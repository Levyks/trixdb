package io.trixdb.jdbc;

import io.trixdb.nativeffi.SqlDialect;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.EnumSource;

import java.io.ByteArrayInputStream;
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
import java.util.UUID;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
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

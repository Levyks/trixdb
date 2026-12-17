package io.trixdb.bench;

import java.math.BigDecimal;
import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.util.HexFormat;
import java.util.Properties;

/**
 * B8 real-vendor comparison harness. Runs equivalent JDBC workflows against
 * embedded TrixDB and disposable real MySQL/Oracle containers. Credentials and
 * URLs are supplied through environment variables so nothing is published.
 */
public final class VendorCompare {
    private VendorCompare() {}

    public static void main(String[] args) throws Exception {
        String mysqlVendorUrl = env("MYSQL_URL",
                "jdbc:mysql://mysql-vendor:3306/trixdb_compare?useSSL=false&allowPublicKeyRetrieval=true&serverTimezone=UTC");
        String oracleVendorUrl = env("ORACLE_URL",
                "jdbc:oracle:thin:@//oracle-vendor:1521/FREEPDB1");
        compareProfile(
                "mysql",
                env("TRIXDB_MYSQL_URL", "jdbc:trixdb:mem:vendor-compare?dialect=mysql&keepAlive=true"),
                mysqlVendorUrl,
                env("MYSQL_USER", "root"),
                env("MYSQL_PASSWORD", "TrixdbQual123"));
        compareProfile(
                "oracle",
                env("TRIXDB_ORACLE_URL", "jdbc:trixdb:mem:vendor-compare-ora?dialect=oracle&keepAlive=true"),
                oracleVendorUrl,
                env("ORACLE_USER", "system"),
                env("ORACLE_PASSWORD", "TrixdbQual123"));
    }

    private static String env(String key, String fallback) {
        String value = System.getenv(key);
        return value == null || value.isBlank() ? fallback : value;
    }

    private static Connection open(String url, String user, String password) throws Exception {
        if (user.isEmpty()) {
            return DriverManager.getConnection(url);
        }
        return DriverManager.getConnection(url, user, password);
    }

    private static void compareProfile(
            String profile,
            String trixUrl,
            String vendorUrl,
            String vendorUser,
            String vendorPassword) throws Exception {
        String suffix = profile.equals("oracle") ? "ORACLE" : "MYSQL";
        String table = "VC_" + suffix;
        String ddl = profile.equals("oracle")
                ? "CREATE TABLE " + table + " (id NUMBER PRIMARY KEY, name VARCHAR2(64), amount NUMBER(12,2), "
                        + "flag NUMBER(1), created_on DATE, updated_at TIMESTAMP(6), payload RAW(32))"
                : "CREATE TABLE " + table + " (id BIGINT PRIMARY KEY, name VARCHAR(64), amount DECIMAL(12,2), "
                        + "flag BOOLEAN, created_on DATE, updated_at TIMESTAMP(6), payload VARBINARY(32))";
        String insert = profile.equals("oracle")
                ? "INSERT INTO " + table + " VALUES (:1, :2, :3, :4, :5, :6, :7)"
                : "INSERT INTO " + table + " VALUES (?, ?, ?, ?, ?, ?, ?)";
        String select = "SELECT id, name, amount, flag, created_on, updated_at, payload FROM " + table + " ORDER BY id";
        String pagination = profile.equals("oracle")
                ? "SELECT id FROM " + table + " ORDER BY id FETCH FIRST ? ROWS ONLY"
                : "SELECT id FROM " + table + " ORDER BY id LIMIT ?";

        String trixTyped;
        String vendorTyped;
        String trixPagination;
        String vendorPagination;
        String trixDatabase;
        String vendorDatabase;
        String trixIdentity;
        String vendorIdentity;
        String trixBatch;
        String vendorBatch;
        String trixRollback;
        String vendorRollback;

        try (Connection trix = open(trixUrl, "", "")) {
            trixTyped = typedWorkflow(trix, table, ddl, insert, select);
            trixPagination = paginationWorkflow(trix, pagination);
            trixDatabase = scalarText(trix, profile.equals("oracle") ? "SELECT SYS_CONTEXT('USERENV','CURRENT_SCHEMA') FROM dual" : "SELECT DATABASE()");
            trixIdentity = identity(trix);
            trixBatch = batchWorkflow(trix, table);
            trixRollback = transactionWorkflow(trix, table, insert);
        }
        try (Connection vendor = open(vendorUrl, vendorUser, vendorPassword)) {
            vendorTyped = typedWorkflow(vendor, table, ddl, insert, select);
            vendorPagination = paginationWorkflow(vendor, pagination);
            vendorDatabase = scalarText(vendor, profile.equals("oracle") ? "SELECT SYS_CONTEXT('USERENV','CURRENT_SCHEMA') FROM dual" : "SELECT DATABASE()");
            vendorIdentity = identity(vendor);
            vendorBatch = batchWorkflow(vendor, table);
            vendorRollback = transactionWorkflow(vendor, table, insert);
        }

        System.out.println("profile=" + profile);
        System.out.println("  typed_match=" + trixTyped.equals(vendorTyped) + " trix=[" + trixTyped + "] vendor=[" + vendorTyped + "]");
        System.out.println("  transaction_match=" + trixRollback.equals(vendorRollback) + " trix=[" + trixRollback + "] vendor=[" + vendorRollback + "]");
        System.out.println("  batch_match=" + trixBatch.equals(vendorBatch) + " trix=[" + trixBatch + "] vendor=[" + vendorBatch + "]");
        System.out.println("  pagination_trix=[" + trixPagination + "] vendor=[" + vendorPagination + "]");
        System.out.println("  schema_expr_trix=[" + trixDatabase + "] vendor=[" + vendorDatabase + "]");
        System.out.println("  identity_trix=[" + trixIdentity + "] vendor=[" + vendorIdentity + "]");
        checkWorkflow(profile, "typed values",
                "1,alpha,12345.67,true,2026-12-16,2026-12-16T12:34:56.123456,01020304"
                        + "|2,null,null,false,null,null,null",
                trixTyped, vendorTyped);
        checkWorkflow(profile, "transactions", "rollbackAbsent=true commitPresent=true", trixRollback, vendorRollback);
        checkWorkflow(profile, "batch", "[1,1]", trixBatch, vendorBatch);
        checkWorkflow(profile, "bound pagination", "ok rows=1 id=1", trixPagination, vendorPagination);
    }

    private static void checkWorkflow(String profile, String workflow, String expected, String trix, String vendor) {
        if (!expected.equals(vendor) || !expected.equals(trix)) {
            throw new AssertionError(profile + " " + workflow + " expected [" + expected
                    + "] but TrixDB returned [" + trix + "] and the reference returned [" + vendor + "]");
        }
    }

    private static String typedWorkflow(Connection c, String table, String ddl, String insert, String select) throws Exception {
        try (Statement st = c.createStatement()) {
            try {
                st.execute("DROP TABLE " + table);
            } catch (SQLException ignored) {
                // disposable schema
            }
            st.execute(ddl);
        }
        try (PreparedStatement ps = c.prepareStatement(insert)) {
            bindTyped(ps, 1L, "alpha", new BigDecimal("12345.67"), true,
                    LocalDate.of(2026, 12, 16), LocalDateTime.of(2026, 12, 16, 12, 34, 56, 123456000),
                    new byte[] {1, 2, 3, 4});
            ps.executeUpdate();
            bindTypedNulls(ps, 2L);
            ps.executeUpdate();
        }
        StringBuilder out = new StringBuilder();
        try (Statement st = c.createStatement(); ResultSet rs = st.executeQuery(select)) {
            while (rs.next()) {
                if (out.length() > 0) out.append('|');
                out.append(rs.getLong(1)).append(',')
                        .append(rs.getString(2)).append(',')
                        .append(rs.getBigDecimal(3)).append(',')
                        .append(rs.getBoolean(4)).append(',')
                        .append(rs.getObject(5, LocalDate.class)).append(',')
                        .append(rs.getObject(6, LocalDateTime.class)).append(',')
                        .append(rs.getBytes(7) == null ? "null" : HexFormat.of().formatHex(rs.getBytes(7)));
            }
        }
        return out.toString();
    }

    private static void bindTyped(PreparedStatement ps, long id, String name, BigDecimal amount,
            boolean flag, LocalDate date, LocalDateTime ts, byte[] payload) throws SQLException {
        ps.setLong(1, id);
        ps.setString(2, name);
        ps.setBigDecimal(3, amount);
        ps.setBoolean(4, flag);
        ps.setDate(5, java.sql.Date.valueOf(date));
        ps.setTimestamp(6, java.sql.Timestamp.valueOf(ts));
        ps.setBytes(7, payload);
    }

    private static void bindTypedNulls(PreparedStatement ps, long id) throws SQLException {
        ps.setLong(1, id);
        ps.setNull(2, java.sql.Types.VARCHAR);
        ps.setNull(3, java.sql.Types.DECIMAL);
        ps.setNull(4, java.sql.Types.BOOLEAN);
        ps.setNull(5, java.sql.Types.DATE);
        ps.setNull(6, java.sql.Types.TIMESTAMP);
        ps.setNull(7, java.sql.Types.VARBINARY);
    }

    private static String paginationWorkflow(Connection c, String sql) {
        try (PreparedStatement ps = c.prepareStatement(sql)) {
            ps.setInt(1, 1);
            int rows = 0;
            long firstId = 0;
            try (ResultSet rs = ps.executeQuery()) {
                while (rs.next()) {
                    if (rows == 0) {
                        firstId = rs.getLong(1);
                    }
                    rows++;
                }
            }
            return "ok rows=" + rows + " id=" + firstId;
        } catch (SQLException e) {
            return "error state=" + e.getSQLState() + " code=" + e.getErrorCode() + " message=" + e.getMessage();
        }
    }

    private static String scalarText(Connection c, String sql) {
        try (Statement st = c.createStatement(); ResultSet rs = st.executeQuery(sql)) {
            return rs.next() ? String.valueOf(rs.getString(1)) : "<no row>";
        } catch (SQLException e) {
            return "error:" + e.getMessage();
        }
    }

    private static String identity(Connection c) throws SQLException {
        DatabaseMetaData md = c.getMetaData();
        return md.getDatabaseProductName() + "/" + md.getDatabaseProductVersion();
    }

    private static String batchWorkflow(Connection c, String table) throws Exception {
        try (Statement st = c.createStatement()) {
            st.executeUpdate("UPDATE " + table + " SET name = 'beta' WHERE id = 1");
            st.executeUpdate("UPDATE " + table + " SET name = 'gamma' WHERE id = 2");
        }
        String update = "UPDATE " + table + " SET name = ? WHERE id = ?";
        try (PreparedStatement ps = c.prepareStatement(update)) {
            ps.setString(1, "delta");
            ps.setLong(2, 1L);
            ps.addBatch();
            ps.setString(1, "epsilon");
            ps.setLong(2, 2L);
            ps.addBatch();
            int[] counts = ps.executeBatch();
            StringBuilder out = new StringBuilder("[");
            for (int i = 0; i < counts.length; i++) {
                if (i > 0) out.append(',');
                out.append(counts[i]);
            }
            return out.append(']').toString();
        }
    }

    private static String transactionWorkflow(Connection c, String table, String insert) throws Exception {
        boolean originalAuto = c.getAutoCommit();
        try {
            c.setAutoCommit(false);
            try (PreparedStatement ps = c.prepareStatement(insert)) {
                bindTyped(ps, 3L, "rolled-back", new BigDecimal("1.00"), true,
                        LocalDate.of(2026, 1, 1), LocalDateTime.of(2026, 1, 1, 0, 0), new byte[] {9});
                ps.executeUpdate();
            }
            c.rollback();
            boolean absent = count(c, table, 3L) == 0;
            try (PreparedStatement ps = c.prepareStatement(insert)) {
                bindTyped(ps, 4L, "committed", new BigDecimal("2.00"), true,
                        LocalDate.of(2026, 1, 2), LocalDateTime.of(2026, 1, 2, 0, 0), new byte[] {8});
                ps.executeUpdate();
            }
            c.commit();
            boolean present = count(c, table, 4L) == 1;
            return "rollbackAbsent=" + absent + " commitPresent=" + present;
        } finally {
            try {
                c.rollback();
            } catch (SQLException ignored) {
                // best effort
            }
            c.setAutoCommit(originalAuto);
        }
    }

    private static int count(Connection c, String table, long id) throws SQLException {
        try (PreparedStatement ps = c.prepareStatement("SELECT COUNT(*) FROM " + table + " WHERE id = ?")) {
            ps.setLong(1, id);
            try (ResultSet rs = ps.executeQuery()) {
                return rs.next() ? rs.getInt(1) : 0;
            }
        }
    }
}

// The reference client of `difftest`: JDBC thin, which reads every server error
// and speaks to 11g through 23ai. Run as a single-file program by the harness.
//
// One request per line, fields separated by tabs, text as hex of UTF-8:
//   O id url user password | C id | R id sql (tag value)*
// Every reply ends with the line "END".

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.io.PrintStream;
import java.math.BigDecimal;
import java.nio.charset.StandardCharsets;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Timestamp;
import java.sql.Types;
import java.time.LocalDateTime;
import java.time.OffsetDateTime;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.Map;
import java.util.Properties;
import oracle.jdbc.OraclePreparedStatement;

public class OracleBridge {
    static final Map<String, Connection> OPEN = new HashMap<>();
    static final PrintStream OUT = new PrintStream(System.out, false, StandardCharsets.US_ASCII);
    static final int TIMEOUT_SECONDS = 20;

    public static void main(String[] args) throws Exception {
        var in = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.US_ASCII));
        for (String line; (line = in.readLine()) != null; ) {
            String[] f = line.split("\t", -1);
            try {
                switch (f[0]) {
                    case "O" -> open(f[1], text(f[2]), text(f[3]), text(f[4]));
                    case "C" -> {
                        Connection c = OPEN.remove(f[1]);
                        if (c != null) {
                            c.rollback();
                            c.close();
                        }
                        OUT.println("DONE");
                    }
                    default -> run(OPEN.get(f[1]), text(f[2]), f);
                }
            } catch (SQLException e) {
                error(e, "E");
            } catch (RuntimeException e) {
                OUT.println("ERR\t0\tE\t" + hex(String.valueOf(e)));
            }
            OUT.println("END");
            OUT.flush();
        }
    }

    static void open(String id, String url, String user, String password) throws SQLException {
        var props = new Properties();
        props.setProperty("user", user);
        props.setProperty("password", password);
        props.setProperty("oracle.net.CONNECT_TIMEOUT", "20000");
        props.setProperty("oracle.jdbc.ReadTimeout", "40000");
        Connection c = DriverManager.getConnection("jdbc:oracle:thin:@//" + url, props);
        c.setAutoCommit(false);
        OPEN.put(id, c);
        OUT.println("DONE");
    }

    static void run(Connection c, String sql, String[] f) throws SQLException {
        String word = firstWord(sql);
        int words = sql.trim().split("\\s+").length;
        if (words == 1 && word.equals("COMMIT")) {
            c.commit();
            OUT.println("DONE");
            return;
        }
        if (words == 1 && word.equals("ROLLBACK")) {
            c.rollback();
            OUT.println("DONE");
            return;
        }
        try (var statement = (OraclePreparedStatement) c.prepareStatement(sql)) {
            statement.setEscapeProcessing(false);
            statement.setQueryTimeout(TIMEOUT_SECONDS);
            for (int at = 3, i = 1; at + 1 < f.length; at += 2, i++) {
                String value = text(f[at + 1]);
                switch (f[at]) {
                    case "i" -> statement.setLong(i, Long.parseLong(value));
                    case "f" -> statement.setDouble(i, Double.parseDouble(value));
                    case "s" -> statement.setString(i, value);
                    case "b" -> statement.setBytes(i, HexFormat.of().parseHex(value));
                    case "d" -> statement.setDATE(i, new oracle.sql.DATE(Timestamp.valueOf(value)));
                    default -> statement.setNull(i, Types.VARCHAR);
                }
            }
            if (!statement.execute()) {
                boolean dml = word.equals("INSERT") || word.equals("UPDATE")
                        || word.equals("DELETE") || word.equals("MERGE");
                OUT.println(dml ? "AFFECTED\t" + statement.getUpdateCount() : "DONE");
                return;
            }
            try (ResultSet rows = statement.getResultSet()) {
                fetch(rows);
            } catch (SQLException e) {
                error(e, "F");
            }
        }
    }

    static void fetch(ResultSet rows) throws SQLException {
        ResultSetMetaData meta = rows.getMetaData();
        int width = meta.getColumnCount();
        var reply = new StringBuilder("ROWS");
        for (int i = 1; i <= width; i++) {
            reply.append('\t').append(hex(meta.getColumnName(i)))
                    .append(':').append(hex(meta.getColumnTypeName(i)));
        }
        while (rows.next()) {
            reply.append("\nR");
            for (int i = 1; i <= width; i++) {
                reply.append('\t').append(cell(rows, i, meta.getColumnTypeName(i)));
            }
        }
        OUT.println(reply);
    }

    static String cell(ResultSet rows, int i, String type) throws SQLException {
        if (rows.getObject(i) == null) {
            return "N";
        }
        switch (type) {
            case "NUMBER", "FLOAT" -> {
                BigDecimal number = rows.getBigDecimal(i);
                return "n" + hex(number.toPlainString());
            }
            case "BINARY_FLOAT", "BINARY_DOUBLE" -> {
                return "n" + hex(rows.getString(i));
            }
            case "DATE", "TIMESTAMP", "TIMESTAMP WITH LOCAL TIME ZONE" -> {
                return "s" + hex(datetime(rows.getObject(i, LocalDateTime.class)));
            }
            case "TIMESTAMP WITH TIME ZONE" -> {
                return "s" + hex(datetime(rows.getObject(i, OffsetDateTime.class).toLocalDateTime()));
            }
            case "INTERVALYM" -> {
                String text = rows.getString(i);
                int sign = text.startsWith("-") ? -1 : 1;
                String[] parts = text.replaceFirst("^[+-]", "").split("-");
                return "y" + hex(Long.toString(
                        sign * (Long.parseLong(parts[0]) * 12 + Long.parseLong(parts[1]))));
            }
            case "INTERVALDS" -> {
                String text = rows.getString(i);
                long sign = text.startsWith("-") ? -1 : 1;
                String[] parts = text.replaceFirst("^[+-]", "").split("[ :]");
                long seconds = Long.parseLong(parts[0]) * 86_400 + Long.parseLong(parts[1]) * 3600
                        + Long.parseLong(parts[2]) * 60;
                long micros = new BigDecimal(parts[3]).movePointRight(6).longValue();
                return "i" + hex(Long.toString(sign * (seconds * 1_000_000 + micros)));
            }
            case "RAW", "LONG RAW", "BLOB" -> {
                return "s" + hex("0x" + HexFormat.of().formatHex(rows.getBytes(i)));
            }
            case "BOOLEAN" -> {
                return "s" + hex(Boolean.toString(rows.getBoolean(i)));
            }
            default -> {
                return "s" + hex(rows.getString(i));
            }
        }
    }

    static String datetime(LocalDateTime t) {
        var out = new StringBuilder(String.format("%04d-%02d-%02d",
                t.getYear(), t.getMonthValue(), t.getDayOfMonth()));
        int micros = t.getNano() / 1000;
        if (t.getHour() != 0 || t.getMinute() != 0 || t.getSecond() != 0 || micros != 0) {
            out.append(String.format(" %02d:%02d:%02d", t.getHour(), t.getMinute(), t.getSecond()));
            if (micros != 0) {
                out.append(String.format(".%06d", micros).replaceAll("0+$", ""));
            }
        }
        return out.toString();
    }

    static String firstWord(String sql) {
        var trimmed = sql.strip();
        int end = 0;
        while (end < trimmed.length() && Character.isLetter(trimmed.charAt(end))) {
            end++;
        }
        return trimmed.substring(0, end).toUpperCase();
    }

    static void error(SQLException e, String phase) {
        OUT.println("ERR\t" + e.getErrorCode() + "\t" + phase + "\t" + hex(String.valueOf(e.getMessage())));
    }

    static String hex(String text) {
        return HexFormat.of().formatHex(text.getBytes(StandardCharsets.UTF_8));
    }

    static String text(String hex) {
        return new String(HexFormat.of().parseHex(hex), StandardCharsets.UTF_8);
    }
}

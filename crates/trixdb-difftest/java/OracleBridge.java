// The reference client of `difftest`: JDBC thin, which reads every server error
// and speaks to 11g through 23ai. Run as a single-file program by the harness.
//
// One request per line, fields separated by tabs, text as hex of UTF-8:
//   O id url user password [prefetch] | C id | R id sql (tag value)*
// Every reply ends with the line "END". Replies:
//   DONE [hex product, hex version, hex driver version after an open]
//   AFFECTED n
//   ERR code phase(P prepare|E execute|F fetch) hex-message rows-delivered
//   ROWS (hex name:hex type:precision:scale:nullable[0|1|2 unknown])*   then one "R" line per row
// Cells are typed, with lossless payloads; nothing is a rendered string:
//   N                      NULL
//   x<hex unscaled>:<scale>  NUMBER/FLOAT exact decimal (unscaled integer in decimal text, hex-encoded)
//   F<8 hex> / D<16 hex>   BINARY_FLOAT / BINARY_DOUBLE raw IEEE bits
//   a|s|z y,mo,d,h,mi,s,nanos[,offset-minutes]   DATE | TIMESTAMP | TIMESTAMP WITH TIME ZONE (local reading)
//   y<months> / i<nanos>   INTERVAL YEAR TO MONTH / DAY TO SECOND
//   b<hex>                 RAW, LONG RAW, BLOB bytes
//   B0 / B1                BOOLEAN
//   t<hex utf8>            everything else, as text

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.io.PrintStream;
import java.math.BigDecimal;
import java.math.BigInteger;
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
                    case "O" -> open(f[1], text(f[2]), text(f[3]), text(f[4]), f.length > 5 && !f[5].isEmpty() ? f[5] : null);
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
                error(e, "E", 0);
            } catch (RuntimeException e) {
                OUT.println("ERR\t0\tE\t" + hex(String.valueOf(e)) + "\t0");
            }
            OUT.println("END");
            OUT.flush();
        }
    }

    static void open(String id, String url, String user, String password, String prefetch) throws SQLException {
        var props = new Properties();
        props.setProperty("user", user);
        props.setProperty("password", password);
        props.setProperty("oracle.net.CONNECT_TIMEOUT", "20000");
        props.setProperty("oracle.jdbc.ReadTimeout", "40000");
        // Rows per round trip, when the run varies it.
        if (prefetch != null) props.setProperty("defaultRowPrefetch", prefetch);
        Connection c = DriverManager.getConnection("jdbc:oracle:thin:@//" + url, props);
        c.setAutoCommit(false);
        OPEN.put(id, c);
        var meta = c.getMetaData();
        String version = meta.getDatabaseProductVersion().split("\n")[0];
        OUT.println("DONE\t" + hex(meta.getDatabaseProductName()) + "\t" + hex(version) + "\t" + hex(meta.getDriverVersion()));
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
        OraclePreparedStatement statement;
        try {
            statement = (OraclePreparedStatement) c.prepareStatement(sql);
        } catch (SQLException e) {
            error(e, "P", 0);
            return;
        }
        try (statement) {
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
            }
        }
    }

    static void fetch(ResultSet rows) throws SQLException {
        ResultSetMetaData meta = rows.getMetaData();
        int width = meta.getColumnCount();
        var reply = new StringBuilder("ROWS");
        for (int i = 1; i <= width; i++) {
            reply.append('\t').append(hex(meta.getColumnName(i)))
                    .append(':').append(hex(meta.getColumnTypeName(i)))
                    .append(':').append(meta.getPrecision(i))
                    .append(':').append(meta.getScale(i))
                    .append(':').append(meta.isNullable(i) == ResultSetMetaData.columnNoNulls ? 0
                            : meta.isNullable(i) == ResultSetMetaData.columnNullable ? 1 : 2);
        }
        int delivered = 0;
        try {
            while (rows.next()) {
                var line = new StringBuilder("\nR");
                for (int i = 1; i <= width; i++) {
                    line.append('\t').append(cell(rows, i, meta.getColumnTypeName(i)));
                }
                reply.append(line);
                delivered++;
            }
        } catch (SQLException e) {
            error(e, "F", delivered);
            return;
        } catch (RuntimeException e) {
            OUT.println("ERR\t0\tF\t" + hex(String.valueOf(e)) + "\t" + delivered);
            return;
        }
        OUT.println(reply);
    }

    static String cell(ResultSet rows, int i, String type) throws SQLException {
        // LONG streams must be consumed once, in column order. A preliminary
        // getObject closes the stream before the second getter.
        if ("LONG".equals(type)) {
            String text = rows.getString(i);
            return text == null ? "N" : "t" + hex(text);
        }
        if ("LONG RAW".equals(type)) {
            byte[] bytes = rows.getBytes(i);
            return bytes == null ? "N" : "b" + HexFormat.of().formatHex(bytes);
        }
        if (rows.getObject(i) == null) {
            return "N";
        }
        switch (type) {
            case "NUMBER", "FLOAT" -> {
                BigDecimal number = rows.getBigDecimal(i);
                return "x" + hex(number.unscaledValue().toString()) + ":" + number.scale();
            }
            case "BINARY_FLOAT" -> {
                return String.format("F%08x", Float.floatToRawIntBits(rows.getFloat(i)));
            }
            case "BINARY_DOUBLE" -> {
                return String.format("D%016x", Double.doubleToRawLongBits(rows.getDouble(i)));
            }
            case "DATE" -> {
                return "a" + local(rows.getObject(i, LocalDateTime.class), null);
            }
            case "TIMESTAMP", "TIMESTAMP WITH LOCAL TIME ZONE" -> {
                return "s" + local(rows.getObject(i, LocalDateTime.class), null);
            }
            case "TIMESTAMP WITH TIME ZONE" -> {
                OffsetDateTime t = rows.getObject(i, OffsetDateTime.class);
                return "z" + local(t.toLocalDateTime(), t.getOffset().getTotalSeconds() / 60);
            }
            case "INTERVALYM" -> {
                String text = rows.getString(i);
                int sign = text.startsWith("-") ? -1 : 1;
                String[] parts = text.replaceFirst("^[+-]", "").split("-");
                return "y" + (sign * (Long.parseLong(parts[0]) * 12 + Long.parseLong(parts[1])));
            }
            case "INTERVALDS" -> {
                String text = rows.getString(i);
                boolean negative = text.startsWith("-");
                String[] parts = text.replaceFirst("^[+-]", "").split("[ :]");
                BigInteger seconds = BigInteger.valueOf(Long.parseLong(parts[0]) * 86_400
                        + Long.parseLong(parts[1]) * 3600 + Long.parseLong(parts[2]) * 60);
                BigInteger nanos = seconds.multiply(BigInteger.valueOf(1_000_000_000L))
                        .add(new BigDecimal(parts[3]).movePointRight(9).toBigIntegerExact());
                return "i" + (negative ? nanos.negate() : nanos);
            }
            case "RAW", "LONG RAW", "BLOB" -> {
                return "b" + HexFormat.of().formatHex(rows.getBytes(i));
            }
            case "BOOLEAN" -> {
                return rows.getBoolean(i) ? "B1" : "B0";
            }
            default -> {
                return "t" + hex(rows.getString(i));
            }
        }
    }

    static String local(LocalDateTime t, Integer offsetMinutes) {
        String text = t.getYear() + "," + t.getMonthValue() + "," + t.getDayOfMonth() + ","
                + t.getHour() + "," + t.getMinute() + "," + t.getSecond() + "," + t.getNano();
        return offsetMinutes == null ? text : text + "," + offsetMinutes;
    }

    static String firstWord(String sql) {
        var trimmed = sql.strip();
        int end = 0;
        while (end < trimmed.length() && Character.isLetter(trimmed.charAt(end))) {
            end++;
        }
        return trimmed.substring(0, end).toUpperCase();
    }

    static void error(SQLException e, String phase, int delivered) {
        OUT.println("ERR\t" + e.getErrorCode() + "\t" + phase + "\t" + hex(String.valueOf(e.getMessage()))
                + "\t" + delivered);
    }

    static String hex(String text) {
        return HexFormat.of().formatHex(text.getBytes(StandardCharsets.UTF_8));
    }

    static String text(String hex) {
        return new String(HexFormat.of().parseHex(hex), StandardCharsets.UTF_8);
    }
}

package io.trixdb.jdbc;

import io.trixdb.nativeffi.OpenOptions;
import io.trixdb.nativeffi.SessionOptions;
import io.trixdb.nativeffi.SqlDialect;

import java.net.URLDecoder;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.sql.SQLException;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.Locale;
import java.util.Map;
import java.util.Optional;
import java.util.Properties;

/**
 * Parsed representation of a TrixDB embedded JDBC URL.
 *
 * <p>Supported forms:</p>
 * <ul>
 *   <li>{@code jdbc:trixdb:mem:?dialect=mysql} (anonymous ephemeral in-memory database)</li>
 *   <li>{@code jdbc:trixdb:mem:<name>?dialect=oracle} (named shared in-memory database)</li>
 *   <li>{@code jdbc:trixdb:file:<path>?dialect=mysql} (persistent file-backed database)</li>
 * </ul>
 *
 * <p>A file takes {@code durability=immediate|none} and {@code pageCacheBytes=<n>},
 * the bytes of its pages kept in memory.</p>
 */
public final class TrixJdbcUrl {
    public static final String PREFIX = "jdbc:trixdb:";

    public enum Mode {
        MEMORY,
        FILE
    }

    private final String rawUrl;
    private final Mode mode;
    private final String target;
    private final SqlDialect dialect;
    private final String schema;
    private final String user;
    private final String password;
    private final boolean autoCommit;
    private final boolean readOnly;
    private final Boolean emptyStringAsNull;
    private final boolean strictVendor;
    private final boolean keepAlive;
    private final OpenOptions openOptions;
    private final int fetchSize;
    private final Map<String, String> rawParams;

    private TrixJdbcUrl(
            String rawUrl,
            Mode mode,
            String target,
            SqlDialect dialect,
            String schema,
            String user,
            String password,
            boolean autoCommit,
            boolean readOnly,
            Boolean emptyStringAsNull,
            boolean strictVendor,
            boolean keepAlive,
            OpenOptions openOptions,
            int fetchSize,
            Map<String, String> rawParams) {
        this.rawUrl = rawUrl;
        this.mode = mode;
        this.target = target;
        this.dialect = dialect;
        this.schema = schema;
        this.user = user;
        this.password = password;
        this.autoCommit = autoCommit;
        this.readOnly = readOnly;
        this.emptyStringAsNull = emptyStringAsNull;
        this.strictVendor = strictVendor;
        this.keepAlive = keepAlive;
        this.openOptions = openOptions;
        this.fetchSize = fetchSize;
        this.rawParams = Collections.unmodifiableMap(rawParams);
    }

    public static boolean accepts(String url) {
        return url != null && url.startsWith(PREFIX);
    }

    public static TrixJdbcUrl parse(String url, Properties info) throws SQLException {
        if (!accepts(url)) {
            throw new SQLException("Unsupported TrixDB JDBC URL: " + url, "08001");
        }
        String remainder = url.substring(PREFIX.length());
        String pathPart;
        String queryPart = "";
        int qIdx = remainder.indexOf('?');
        if (qIdx >= 0) {
            pathPart = remainder.substring(0, qIdx);
            queryPart = remainder.substring(qIdx + 1);
        } else {
            pathPart = remainder;
        }

        Mode mode;
        String target;
        if (pathPart.startsWith("mem:")) {
            mode = Mode.MEMORY;
            target = pathPart.substring("mem:".length());
        } else if (pathPart.equals("mem")) {
            mode = Mode.MEMORY;
            target = "";
        } else if (pathPart.startsWith("file:")) {
            mode = Mode.FILE;
            target = pathPart.substring("file:".length());
            if (target.isBlank()) {
                throw new SQLException("File URL requires a non-empty path: " + url, "08001");
            }
        } else {
            throw new SQLException(
                    "TrixDB JDBC URL must start with jdbc:trixdb:mem: or jdbc:trixdb:file: (got: " + url + ")",
                    "08001");
        }

        Map<String, String> params = new LinkedHashMap<>();
        if (info != null) {
            for (String key : info.stringPropertyNames()) {
                params.put(key.toLowerCase(Locale.ROOT), info.getProperty(key));
            }
        }
        if (!queryPart.isEmpty()) {
            for (String pair : queryPart.split("&")) {
                if (pair.isEmpty()) {
                    continue;
                }
                int eq = pair.indexOf('=');
                String k = eq >= 0 ? pair.substring(0, eq) : pair;
                String v = eq >= 0 ? pair.substring(eq + 1) : "";
                String decodedK = URLDecoder.decode(k, StandardCharsets.UTF_8).toLowerCase(Locale.ROOT);
                String decodedV = URLDecoder.decode(v, StandardCharsets.UTF_8);
                params.put(decodedK, decodedV);
            }
        }

        SqlDialect dialect = parseDialect(params.get("dialect"));
        String schema = blankToNull(params.get("schema"));
        String user = blankToNull(params.get("user"));
        String password = params.get("password");
        // JDBC spec: new connections default to autoCommit = true unless explicitly overridden
        boolean autoCommit = parseBool(params.get("autocommit"), true);
        boolean readOnly = parseBool(params.get("readonly"), false);
        Boolean emptyStringAsNull = params.containsKey("emptystringasnull")
                ? parseBool(params.get("emptystringasnull"), dialect == SqlDialect.ORACLE)
                : null;
        boolean strictVendor = parseBool(params.get("strictvendor"), false);
        boolean keepAlive = parseBool(params.get("keepalive"), false);
        OpenOptions openOptions = new OpenOptions(
                parseDurability(params.get("durability")),
                parsePageCacheBytes(params.get("pagecachebytes")));
        int fetchSize = parsePositiveInt(params.get("fetchsize"), 512, "fetchSize");

        return new TrixJdbcUrl(
                url,
                mode,
                target,
                dialect,
                schema,
                user,
                password,
                autoCommit,
                readOnly,
                emptyStringAsNull,
                strictVendor,
                keepAlive,
                openOptions,
                fetchSize,
                params);
    }

    private static SqlDialect parseDialect(String raw) throws SQLException {
        if (raw == null || raw.isBlank()) {
            return SqlDialect.MY_SQL;
        }
        return switch (raw.trim().toLowerCase(Locale.ROOT)) {
            case "mysql" -> SqlDialect.MY_SQL;
            case "oracle" -> SqlDialect.ORACLE;
            default -> throw new SQLException(
                    "Unsupported TrixDB dialect '" + raw + "'; expected 'mysql' or 'oracle'", "08001");
        };
    }

    private static boolean parseDurability(String raw) throws SQLException {
        if (raw == null || raw.isBlank()) {
            return true;
        }
        return switch (raw.trim().toLowerCase(Locale.ROOT)) {
            case "immediate", "true", "sync" -> true;
            case "none", "volatile", "false" -> false;
            default -> throw new SQLException(
                    "Unsupported durability mode '" + raw + "'; expected 'immediate' or 'none'", "08001");
        };
    }

    /** Bytes of the file's pages kept in memory, or empty for the engine's default. */
    private static Optional<Long> parsePageCacheBytes(String raw) throws SQLException {
        if (raw == null || raw.isBlank()) {
            return Optional.empty();
        }
        try {
            long bytes = Long.parseLong(raw.trim());
            if (bytes <= 0) {
                throw new SQLException("pageCacheBytes must be positive: " + raw, "08001");
            }
            return Optional.of(bytes);
        } catch (NumberFormatException e) {
            throw new SQLException("Invalid integer for pageCacheBytes: " + raw, "08001", e);
        }
    }

    private static boolean parseBool(String raw, boolean defaultValue) throws SQLException {
        if (raw == null || raw.isBlank()) {
            return defaultValue;
        }
        return switch (raw.trim().toLowerCase(Locale.ROOT)) {
            case "true", "1", "yes", "on" -> true;
            case "false", "0", "no", "off" -> false;
            default -> throw new SQLException("Invalid boolean option value: " + raw, "08001");
        };
    }

    private static int parsePositiveInt(String raw, int defaultValue, String name) throws SQLException {
        if (raw == null || raw.isBlank()) {
            return defaultValue;
        }
        try {
            int val = Integer.parseInt(raw.trim());
            if (val <= 0) {
                throw new SQLException(name + " must be positive: " + raw, "08001");
            }
            return val;
        } catch (NumberFormatException e) {
            throw new SQLException("Invalid integer for " + name + ": " + raw, "08001", e);
        }
    }

    private static String blankToNull(String value) {
        return (value == null || value.isBlank()) ? null : value;
    }

    public String rawUrl() { return rawUrl; }
    public Mode mode() { return mode; }
    public String target() { return target; }
    public boolean isAnonymousMemory() { return mode == Mode.MEMORY && target.isEmpty(); }
    public Path filePath() { return mode == Mode.FILE ? Path.of(target).toAbsolutePath().normalize() : null; }
    public SqlDialect dialect() { return dialect; }
    public String schema() { return schema; }
    public String user() { return user; }
    public String password() { return password; }
    public boolean autoCommit() { return autoCommit; }
    public boolean readOnly() { return readOnly; }
    public Boolean emptyStringAsNull() { return emptyStringAsNull; }
    public boolean strictVendor() { return strictVendor; }
    public boolean keepAlive() { return keepAlive; }
    public OpenOptions openOptions() { return openOptions; }
    public int fetchSize() { return fetchSize; }
    public Map<String, String> rawParams() { return rawParams; }

    /**
     * The schema a connection opens with. The URL names a store as a MySQL URL
     * names a database, so without one the default database is selected.
     */
    static Optional<String> initialSchema(SqlDialect dialect, String schema) {
        return schema == null && dialect == SqlDialect.MY_SQL
                ? Optional.of("DEFAULT")
                : Optional.ofNullable(schema);
    }

    public SessionOptions toSessionOptions() {
        return new SessionOptions(
                dialect,
                initialSchema(dialect, schema),
                Optional.ofNullable(user),
                Optional.of(autoCommit),
                readOnly,
                Optional.ofNullable(emptyStringAsNull),
                Optional.empty(),
                strictVendor);
    }
}

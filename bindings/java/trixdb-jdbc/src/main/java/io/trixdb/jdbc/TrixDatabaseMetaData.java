package io.trixdb.jdbc;

import io.trixdb.nativeffi.ColumnDescriptor;
import io.trixdb.nativeffi.FfiRow;
import io.trixdb.nativeffi.FfiValue;
import io.trixdb.nativeffi.SqlDialect;
import io.trixdb.nativeffi.SqlTypeTag;
import io.trixdb.nativeffi.TrixNative;

import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.RowIdLifetime;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Optional;
import java.util.regex.Pattern;

/**
 * {@link DatabaseMetaData} derived from TrixDB's visible engine dictionaries.
 *
 * <p>Query failures propagate as {@link SQLException}; pattern matching honors
 * the advertised backslash escape; catalog/schema filtering follows the
 * profile's identifier mapping (MySQL catalogs/schemas are the same namespace,
 * Oracle catalogs are absent and schemas are owners).</p>
 */
public final class TrixDatabaseMetaData implements DatabaseMetaData {
    private final TrixConnection connection;

    TrixDatabaseMetaData(TrixConnection connection) {
        this.connection = connection;
    }

    private void ensureOpen() throws SQLException {
        connection.ensureOpen();
    }

    private boolean isOracle() {
        return connection.dialect() == SqlDialect.ORACLE;
    }

    private static ColumnDescriptor col(String name, SqlTypeTag tag) {
        return new ColumnDescriptor(
                name, tag, true, Optional.empty(), Optional.empty(),
                Optional.empty(), Optional.empty(), List.of());
    }

    private static ColumnDescriptor colNn(String name, SqlTypeTag tag) {
        return new ColumnDescriptor(
                name, tag, false, Optional.empty(), Optional.empty(),
                Optional.empty(), Optional.empty(), List.of());
    }

    private static FfiValue str(String s) {
        return s == null ? FfiValue.Null.INSTANCE : new FfiValue.Varchar(s);
    }

    private static FfiValue i64(long v) {
        return new FfiValue.Int64(v);
    }

    private static FfiValue bool(boolean v) {
        return new FfiValue.Bool(v);
    }

    private static FfiValue nullValue() {
        return FfiValue.Null.INSTANCE;
    }

    private interface RowHandler {
        void handle(ResultSet rs) throws SQLException;
    }

    private void query(String sql, RowHandler handler) throws SQLException {
        ensureOpen();
        try (PreparedStatement ps = connection.prepareStatement(sql);
             ResultSet rs = ps.executeQuery()) {
            while (rs.next()) {
                handler.handle(rs);
            }
        }
    }

    private void queryStatement(String sql, RowHandler handler) throws SQLException {
        ensureOpen();
        try (Statement st = connection.createStatement();
             ResultSet rs = st.executeQuery(sql)) {
            while (rs.next()) {
                handler.handle(rs);
            }
        }
    }

    @Override public Connection getConnection() { return connection; }
    @Override public String getURL() { return connection.url(); }

    @Override
    public String getUserName() throws SQLException {
        ensureOpen();
        return connection.session().state().user();
    }

    @Override public String getDatabaseProductName() { return "TrixDB"; }
    @Override public String getDatabaseProductVersion() { return TrixNative.engineVersion(); }
    @Override public int getDatabaseMajorVersion() { return 0; }
    @Override public int getDatabaseMinorVersion() { return 1; }
    @Override public String getDriverName() { return "TrixDB Embedded JDBC Driver"; }
    @Override public String getDriverVersion() { return TrixDriver.MAJOR_VERSION + "." + TrixDriver.MINOR_VERSION + ".0"; }
    @Override public int getDriverMajorVersion() { return TrixDriver.MAJOR_VERSION; }
    @Override public int getDriverMinorVersion() { return TrixDriver.MINOR_VERSION; }
    @Override public int getJDBCMajorVersion() { return 4; }
    @Override public int getJDBCMinorVersion() { return 3; }

    @Override public String getIdentifierQuoteString() { return isOracle() ? "\"" : "`"; }
    @Override public String getSearchStringEscape() { return "\\"; }
    @Override public String getExtraNameCharacters() { return isOracle() ? "$#" : ""; }
    @Override public boolean isReadOnly() throws SQLException { return connection.isReadOnly(); }
    @Override public boolean allProceduresAreCallable() { return false; }
    @Override public boolean allTablesAreSelectable() { return true; }
    @Override public boolean nullsAreSortedHigh() { return isOracle(); }
    @Override public boolean nullsAreSortedLow() { return !isOracle(); }
    @Override public boolean nullsAreSortedAtStart() { return false; }
    @Override public boolean nullsAreSortedAtEnd() { return false; }
    @Override public boolean usesLocalFiles() { return connection.url().startsWith("jdbc:trixdb:file:"); }
    @Override public boolean usesLocalFilePerTable() { return false; }
    @Override public boolean supportsMixedCaseIdentifiers() { return false; }
    @Override public boolean storesUpperCaseIdentifiers() { return isOracle(); }
    @Override public boolean storesLowerCaseIdentifiers() { return !isOracle(); }
    @Override public boolean storesMixedCaseIdentifiers() { return false; }
    @Override public boolean supportsMixedCaseQuotedIdentifiers() { return true; }
    @Override public boolean storesUpperCaseQuotedIdentifiers() { return false; }
    @Override public boolean storesLowerCaseQuotedIdentifiers() { return false; }
    @Override public boolean storesMixedCaseQuotedIdentifiers() { return true; }
    @Override public String getSQLKeywords() { return ""; }
    @Override public String getNumericFunctions() { return "ABS,CEIL,FLOOR,MOD,POWER,ROUND,SQRT"; }
    @Override public String getStringFunctions() { return "CONCAT,LENGTH,LOWER,LTRIM,REPLACE,RTRIM,SUBSTR,TRIM,UPPER"; }
    @Override public String getSystemFunctions() { return "COALESCE,NULLIF"; }
    @Override public String getTimeDateFunctions() { return "CURRENT_DATE,CURRENT_TIMESTAMP"; }
    @Override public boolean supportsAlterTableWithAddColumn() { return true; }
    @Override public boolean supportsAlterTableWithDropColumn() { return true; }
    @Override public boolean supportsColumnAliasing() { return true; }
    @Override public boolean nullPlusNonNullIsNull() { return true; }
    @Override public boolean supportsConvert() { return false; }
    @Override public boolean supportsConvert(int fromType, int toType) { return false; }
    @Override public boolean supportsTableCorrelationNames() { return true; }
    @Override public boolean supportsDifferentTableCorrelationNames() { return false; }
    @Override public boolean supportsExpressionsInOrderBy() { return true; }
    @Override public boolean supportsOrderByUnrelated() { return true; }
    @Override public boolean supportsGroupBy() { return true; }
    @Override public boolean supportsGroupByUnrelated() { return true; }
    @Override public boolean supportsGroupByBeyondSelect() { return true; }
    @Override public boolean supportsLikeEscapeClause() { return true; }
    @Override public boolean supportsMultipleResultSets() { return false; }
    @Override public boolean supportsMultipleTransactions() { return true; }
    @Override public boolean supportsNonNullableColumns() { return true; }
    @Override public boolean supportsMinimumSQLGrammar() { return true; }
    @Override public boolean supportsCoreSQLGrammar() { return true; }
    @Override public boolean supportsExtendedSQLGrammar() { return false; }
    @Override public boolean supportsANSI92EntryLevelSQL() { return true; }
    @Override public boolean supportsANSI92IntermediateSQL() { return false; }
    @Override public boolean supportsANSI92FullSQL() { return false; }
    @Override public boolean supportsIntegrityEnhancementFacility() { return true; }
    @Override public boolean supportsOuterJoins() { return true; }
    @Override public boolean supportsFullOuterJoins() { return isOracle(); }
    @Override public boolean supportsLimitedOuterJoins() { return true; }
    @Override public String getSchemaTerm() { return isOracle() ? "schema" : "database"; }
    @Override public String getProcedureTerm() { return "procedure"; }
    @Override public String getCatalogTerm() { return "catalog"; }
    @Override public boolean isCatalogAtStart() { return true; }
    @Override public String getCatalogSeparator() { return "."; }
    @Override public boolean supportsSchemasInDataManipulation() { return true; }
    @Override public boolean supportsSchemasInProcedureCalls() { return false; }
    @Override public boolean supportsSchemasInTableDefinitions() { return true; }
    @Override public boolean supportsSchemasInIndexDefinitions() { return true; }
    @Override public boolean supportsSchemasInPrivilegeDefinitions() { return true; }
    @Override public boolean supportsCatalogsInDataManipulation() { return false; }
    @Override public boolean supportsCatalogsInProcedureCalls() { return false; }
    @Override public boolean supportsCatalogsInTableDefinitions() { return false; }
    @Override public boolean supportsCatalogsInIndexDefinitions() { return false; }
    @Override public boolean supportsCatalogsInPrivilegeDefinitions() { return false; }
    @Override public boolean supportsPositionedDelete() { return false; }
    @Override public boolean supportsPositionedUpdate() { return false; }
    @Override public boolean supportsSelectForUpdate() { return true; }
    @Override public boolean supportsStoredProcedures() { return false; }
    @Override public boolean supportsSubqueriesInComparisons() { return true; }
    @Override public boolean supportsSubqueriesInExists() { return true; }
    @Override public boolean supportsSubqueriesInIns() { return true; }
    @Override public boolean supportsSubqueriesInQuantifieds() { return true; }
    @Override public boolean supportsCorrelatedSubqueries() { return true; }
    @Override public boolean supportsUnion() { return true; }
    @Override public boolean supportsUnionAll() { return true; }
    @Override public boolean supportsOpenCursorsAcrossCommit() { return true; }
    @Override public boolean supportsOpenCursorsAcrossRollback() { return true; }
    @Override public boolean supportsOpenStatementsAcrossCommit() { return true; }
    @Override public boolean supportsOpenStatementsAcrossRollback() { return true; }
    @Override public int getMaxBinaryLiteralLength() { return 0; }
    @Override public int getMaxCharLiteralLength() { return 0; }
    @Override public int getMaxColumnNameLength() { return 128; }
    @Override public int getMaxColumnsInGroupBy() { return 0; }
    @Override public int getMaxColumnsInIndex() { return 0; }
    @Override public int getMaxColumnsInOrderBy() { return 0; }
    @Override public int getMaxColumnsInSelect() { return 0; }
    @Override public int getMaxColumnsInTable() { return 0; }
    @Override public int getMaxConnections() { return 0; }
    @Override public int getMaxCursorNameLength() { return 0; }
    @Override public int getMaxIndexLength() { return 0; }
    @Override public int getMaxSchemaNameLength() { return 128; }
    @Override public int getMaxProcedureNameLength() { return 128; }
    @Override public int getMaxCatalogNameLength() { return 128; }
    @Override public int getMaxRowSize() { return 0; }
    @Override public boolean doesMaxRowSizeIncludeBlobs() { return false; }
    @Override public int getMaxStatementLength() { return 0; }
    @Override public int getMaxStatements() { return 0; }
    @Override public int getMaxTableNameLength() { return 128; }
    @Override public int getMaxTablesInSelect() { return 0; }
    @Override public int getMaxUserNameLength() { return 128; }
    @Override public int getDefaultTransactionIsolation() {
        return isOracle() ? Connection.TRANSACTION_READ_COMMITTED : Connection.TRANSACTION_REPEATABLE_READ;
    }
    @Override public boolean supportsTransactions() { return true; }
    @Override public boolean supportsTransactionIsolationLevel(int level) {
        return switch (level) {
            case Connection.TRANSACTION_READ_COMMITTED -> true;
            // Oracle SERIALIZABLE is snapshot isolation. MySQL's would also
            // lock what plain reads see, which the engine does not do.
            case Connection.TRANSACTION_SERIALIZABLE -> isOracle();
            // MySQL READ UNCOMMITTED runs with READ COMMITTED guarantees.
            case Connection.TRANSACTION_REPEATABLE_READ, Connection.TRANSACTION_READ_UNCOMMITTED -> !isOracle();
            default -> false;
        };
    }
    @Override public boolean supportsDataDefinitionAndDataManipulationTransactions() { return true; }
    @Override public boolean supportsDataManipulationTransactionsOnly() { return false; }
    @Override public boolean dataDefinitionCausesTransactionCommit() { return true; }
    @Override public boolean dataDefinitionIgnoredInTransactions() { return false; }
    @Override public boolean supportsResultSetType(int type) { return type == ResultSet.TYPE_FORWARD_ONLY; }
    @Override public boolean supportsResultSetConcurrency(int type, int concurrency) {
        return type == ResultSet.TYPE_FORWARD_ONLY && concurrency == ResultSet.CONCUR_READ_ONLY;
    }
    @Override public boolean ownUpdatesAreVisible(int type) { return false; }
    @Override public boolean ownDeletesAreVisible(int type) { return false; }
    @Override public boolean ownInsertsAreVisible(int type) { return false; }
    @Override public boolean othersUpdatesAreVisible(int type) { return false; }
    @Override public boolean othersDeletesAreVisible(int type) { return false; }
    @Override public boolean othersInsertsAreVisible(int type) { return false; }
    @Override public boolean updatesAreDetected(int type) { return false; }
    @Override public boolean deletesAreDetected(int type) { return false; }
    @Override public boolean insertsAreDetected(int type) { return false; }
    @Override public boolean supportsBatchUpdates() { return true; }
    @Override public boolean supportsSavepoints() { return true; }
    @Override public boolean supportsNamedParameters() { return false; }
    @Override public boolean supportsMultipleOpenResults() { return false; }
    @Override public boolean supportsGetGeneratedKeys() { return true; }
    @Override public boolean supportsResultSetHoldability(int holdability) {
        return holdability == ResultSet.HOLD_CURSORS_OVER_COMMIT;
    }
    @Override public int getResultSetHoldability() { return ResultSet.HOLD_CURSORS_OVER_COMMIT; }
    @Override public int getSQLStateType() { return sqlStateSQL; }
    @Override public boolean locatorsUpdateCopy() { return false; }
    @Override public boolean supportsStatementPooling() { return false; }
    @Override public RowIdLifetime getRowIdLifetime() { return RowIdLifetime.ROWID_UNSUPPORTED; }
    @Override public boolean supportsStoredFunctionsUsingCallSyntax() { return false; }
    @Override public boolean autoCommitFailureClosesAllResultSets() { return false; }
    @Override public boolean generatedKeyAlwaysReturned() { return false; }

    // ------------------------------------------------------------------
    // Identifier and pattern filtering
    // ------------------------------------------------------------------

    private static boolean matchesExact(String value, String requested) {
        if (requested == null || requested.isEmpty()) {
            return true;
        }
        return value != null && value.equalsIgnoreCase(requested);
    }

    private boolean catalogMatches(String catalog, String schema) {
        if (catalog == null || catalog.isEmpty()) {
            return true;
        }
        if (isOracle()) {
            return false;
        }
        return schema != null && catalog.equalsIgnoreCase(schema);
    }

    /**
     * JDBC metadata pattern matching with the advertised backslash escape:
     * {@code %} and {@code _} are wildcards, {@code \x} matches the literal x.
     */
    static boolean matchesPattern(String value, String pattern) {
        if (pattern == null) {
            return true;
        }
        if (value == null) {
            return false;
        }
        StringBuilder regex = new StringBuilder(pattern.length() * 2 + 8);
        int i = 0;
        while (i < pattern.length()) {
            char c = pattern.charAt(i++);
            if (c == '\\' && i < pattern.length()) {
                char literal = pattern.charAt(i++);
                regex.append(Pattern.quote(String.valueOf(literal)));
            } else if (c == '%') {
                regex.append(".*");
            } else if (c == '_') {
                regex.append('.');
            } else {
                regex.append(Pattern.quote(String.valueOf(c)));
            }
        }
        return Pattern.compile(
                regex.toString(),
                Pattern.CASE_INSENSITIVE | Pattern.UNICODE_CASE | Pattern.DOTALL)
                .matcher(value)
                .matches();
    }

    private static boolean containsIgnoreCase(String[] arr, String target) {
        for (String item : arr) {
            if (item != null && item.equalsIgnoreCase(target)) {
                return true;
            }
        }
        return false;
    }

    private static String valueOrNull(ResultSet rs, int index) throws SQLException {
        String v = rs.getString(index);
        return rs.wasNull() ? null : v;
    }

    private static Long longOrNull(ResultSet rs, int index) throws SQLException {
        long v = rs.getLong(index);
        return rs.wasNull() ? null : v;
    }

    private String tableCatalogColumn(String schema) {
        return isOracle() ? null : schema;
    }

    // ------------------------------------------------------------------
    // Tables, columns, schemas, catalogs
    // ------------------------------------------------------------------

    @Override
    public ResultSet getTables(
            String catalog, String schemaPattern, String tableNamePattern, String[] types)
            throws SQLException {
        ensureOpen();
        List<ColumnDescriptor> cols = List.of(
                col("TABLE_CAT", SqlTypeTag.VARCHAR),
                col("TABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("TABLE_NAME", SqlTypeTag.VARCHAR),
                colNn("TABLE_TYPE", SqlTypeTag.VARCHAR),
                col("REMARKS", SqlTypeTag.VARCHAR),
                col("TYPE_CAT", SqlTypeTag.VARCHAR),
                col("TYPE_SCHEM", SqlTypeTag.VARCHAR),
                col("TYPE_NAME", SqlTypeTag.VARCHAR),
                col("SELF_REFERENCING_COL_NAME", SqlTypeTag.VARCHAR),
                col("REF_GENERATION", SqlTypeTag.VARCHAR));

        List<FfiRow> rows = new ArrayList<>();
        if (isOracle()) {
            query(
                    "SELECT OWNER, TABLE_NAME FROM ALL_TABLES ORDER BY OWNER, TABLE_NAME",
                    rs -> {
                        String schem = rs.getString(1);
                        String name = rs.getString(2);
                        addTableRow(rows, catalog, schemaPattern, tableNamePattern, types,
                                schem, name, "TABLE");
                    });
            query(
                    "SELECT OWNER, VIEW_NAME FROM ALL_VIEWS ORDER BY OWNER, VIEW_NAME",
                    rs -> {
                        String schem = rs.getString(1);
                        String name = rs.getString(2);
                        addTableRow(rows, catalog, schemaPattern, tableNamePattern, types,
                                schem, name, "VIEW");
                    });
        } else {
            query(
                    "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE FROM INFORMATION_SCHEMA.TABLES "
                            + "ORDER BY TABLE_SCHEMA, TABLE_NAME",
                    rs -> {
                        String schem = rs.getString(1);
                        String name = rs.getString(2);
                        String raw = rs.getString(3);
                        String type = "BASE TABLE".equalsIgnoreCase(raw) ? "TABLE" : raw;
                        addTableRow(rows, catalog, schemaPattern, tableNamePattern, types,
                                schem, name, type);
                    });
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    private void addTableRow(
            List<FfiRow> rows,
            String catalog,
            String schemaPattern,
            String tableNamePattern,
            String[] types,
            String schem,
            String name,
            String jdbcType) {
        if (!catalogMatches(catalog, schem)) return;
        if (!matchesPattern(schem, schemaPattern)) return;
        if (!matchesPattern(name, tableNamePattern)) return;
        if (types != null && types.length > 0 && !containsIgnoreCase(types, jdbcType)) return;
        rows.add(new FfiRow(List.of(
                str(tableCatalogColumn(schem)),
                str(schem),
                str(name),
                str(jdbcType),
                str(""),
                nullValue(),
                nullValue(),
                nullValue(),
                nullValue(),
                nullValue())));
    }

    @Override
    public ResultSet getColumns(
            String catalog, String schemaPattern, String tableNamePattern, String columnNamePattern)
            throws SQLException {
        ensureOpen();
        List<ColumnDescriptor> cols = List.of(
                col("TABLE_CAT", SqlTypeTag.VARCHAR),
                col("TABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("TABLE_NAME", SqlTypeTag.VARCHAR),
                col("COLUMN_NAME", SqlTypeTag.VARCHAR),
                col("DATA_TYPE", SqlTypeTag.INT64),
                col("TYPE_NAME", SqlTypeTag.VARCHAR),
                col("COLUMN_SIZE", SqlTypeTag.INT64),
                col("BUFFER_LENGTH", SqlTypeTag.INT64),
                col("DECIMAL_DIGITS", SqlTypeTag.INT64),
                col("NUM_PREC_RADIX", SqlTypeTag.INT64),
                col("NULLABLE", SqlTypeTag.INT64),
                col("REMARKS", SqlTypeTag.VARCHAR),
                col("COLUMN_DEF", SqlTypeTag.VARCHAR),
                col("SQL_DATA_TYPE", SqlTypeTag.INT64),
                col("SQL_DATETIME_SUB", SqlTypeTag.INT64),
                col("CHAR_OCTET_LENGTH", SqlTypeTag.INT64),
                col("ORDINAL_POSITION", SqlTypeTag.INT64),
                col("IS_NULLABLE", SqlTypeTag.VARCHAR),
                col("SCOPE_CATALOG", SqlTypeTag.VARCHAR),
                col("SCOPE_SCHEMA", SqlTypeTag.VARCHAR),
                col("SCOPE_TABLE", SqlTypeTag.VARCHAR),
                col("SOURCE_DATA_TYPE", SqlTypeTag.INT64),
                col("IS_AUTOINCREMENT", SqlTypeTag.VARCHAR),
                col("IS_GENERATEDCOLUMN", SqlTypeTag.VARCHAR));

        List<FfiRow> rows = new ArrayList<>();
        if (isOracle()) {
            query(
                    "SELECT OWNER, TABLE_NAME, COLUMN_NAME, DATA_TYPE, DATA_LENGTH, DATA_PRECISION, "
                            + "DATA_SCALE, NULLABLE, COLUMN_ID, CHAR_LENGTH, DATA_DEFAULT, IDENTITY_COLUMN "
                            + "FROM ALL_TAB_COLS WHERE USER_GENERATED = 'YES' ORDER BY OWNER, TABLE_NAME, COLUMN_ID",
                    rs -> {
                        String schem = rs.getString(1);
                        String table = rs.getString(2);
                        String colName = rs.getString(3);
                        if (!catalogMatches(catalog, schem)) return;
                        if (!matchesPattern(schem, schemaPattern)) return;
                        if (!matchesPattern(table, tableNamePattern)) return;
                        if (!matchesPattern(colName, columnNamePattern)) return;
                        String typeName = rs.getString(4);
                        Long dataLen = longOrNull(rs, 5);
                        Long precision = longOrNull(rs, 6);
                        Long scale = longOrNull(rs, 7);
                        String nullableStr = rs.getString(8);
                        long ordinal = rs.getLong(9);
                        Long charLen = longOrNull(rs, 10);
                        String columnDef = valueOrNull(rs, 11);
                        addColumnRow(rows, schem, table, colName, typeName, typeName,
                                dataLen, precision, scale, charLen, nullableStr, ordinal,
                                columnDef, true, "YES".equalsIgnoreCase(rs.getString(12)));
                    });
        } else {
            query(
                    "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, DATA_TYPE, COLUMN_TYPE, "
                            + "CHARACTER_MAXIMUM_LENGTH, NUMERIC_PRECISION, NUMERIC_SCALE, "
                            + "IS_NULLABLE, ORDINAL_POSITION, COLUMN_DEFAULT, EXTRA "
                            + "FROM INFORMATION_SCHEMA.COLUMNS "
                            + "ORDER BY TABLE_SCHEMA, TABLE_NAME, ORDINAL_POSITION",
                    rs -> {
                        String schem = rs.getString(1);
                        String table = rs.getString(2);
                        String colName = rs.getString(3);
                        if (!catalogMatches(catalog, schem)) return;
                        if (!matchesPattern(schem, schemaPattern)) return;
                        if (!matchesPattern(table, tableNamePattern)) return;
                        if (!matchesPattern(colName, columnNamePattern)) return;
                        String typeName = rs.getString(4);
                        String columnType = rs.getString(5);
                        Long charLen = longOrNull(rs, 6);
                        Long precision = longOrNull(rs, 7);
                        Long scale = longOrNull(rs, 8);
                        String nullableStr = rs.getString(9);
                        long ordinal = rs.getLong(10);
                        String columnDef = valueOrNull(rs, 11);
                        String extra = rs.getString(12);
                        addColumnRow(rows, schem, table, colName, typeName, columnType,
                                charLen, precision, scale, charLen, nullableStr, ordinal,
                                columnDef, false, extra != null
                                        && extra.toLowerCase(Locale.ROOT).contains("auto_increment"));
                    });
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    private void addColumnRow(
            List<FfiRow> rows,
            String schem,
            String table,
            String colName,
            String typeName,
            String columnType,
            Long length,
            Long precision,
            Long scale,
            Long charLen,
            String nullableStr,
            long ordinal,
            String columnDef,
            boolean oracle,
            boolean identity) {
        boolean isNullable = "Y".equalsIgnoreCase(nullableStr) || "YES".equalsIgnoreCase(nullableStr);
        int jdbcType = mapJdbcType(typeName, columnType, oracle);
        boolean numeric = jdbcType == Types.BIGINT || jdbcType == Types.INTEGER
                || jdbcType == Types.SMALLINT || jdbcType == Types.TINYINT
                || jdbcType == Types.DECIMAL || jdbcType == Types.NUMERIC
                || jdbcType == Types.DOUBLE || jdbcType == Types.FLOAT
                || jdbcType == Types.REAL;
        Long columnSize;
        if (precision != null) {
            columnSize = precision;
        } else if (!numeric && length != null) {
            columnSize = length;
        } else if (length != null) {
            columnSize = length;
        } else {
            columnSize = null;
        }
        Long octetLength = null;
        if (isCharacterType(typeName) && charLen != null) {
            octetLength = charLen;
        }
        String autoIncrement = identity ? "YES" : "NO";
        String effectiveDefault = identity ? null : columnDef;
        long columnDecimalDigits = scale != null ? scale : 0L;
        Long radix = numeric ? 10L : null;
        rows.add(new FfiRow(List.of(
                str(tableCatalogColumn(schem)),
                str(schem),
                str(table),
                str(colName),
                i64(jdbcType),
                str(typeName),
                columnSize == null ? nullValue() : i64(columnSize),
                nullValue(),
                scale == null && !numeric ? nullValue() : i64(columnDecimalDigits),
                radix == null ? nullValue() : i64(radix),
                i64(isNullable ? columnNullable : columnNoNulls),
                str(""),
                str(effectiveDefault),
                nullValue(),
                nullValue(),
                octetLength == null ? nullValue() : i64(octetLength),
                i64(ordinal),
                str(isNullable ? "YES" : "NO"),
                nullValue(),
                nullValue(),
                nullValue(),
                nullValue(),
                str(autoIncrement),
                str("NO"))));
    }

    private static boolean isCharacterType(String typeName) {
        if (typeName == null) return false;
        String up = typeName.toUpperCase();
        return up.startsWith("VARCHAR") || up.startsWith("CHAR") || up.startsWith("NCHAR")
                || up.equals("TEXT") || up.equals("CLOB") || up.equals("LONGTEXT");
    }

    private static int mapJdbcType(String typeName, String columnType, boolean oracle) {
        if (typeName == null) return Types.OTHER;
        String up = typeName.trim().toUpperCase();
        String ct = columnType == null ? "" : columnType.trim().toUpperCase();
        if (up.startsWith("TIMESTAMP")) {
            return up.contains("TIME ZONE") ? Types.TIMESTAMP_WITH_TIMEZONE : Types.TIMESTAMP;
        }
        if (up.equals("DATE") || up.equals("DATEONLY") || up.equals("DATETIME")) {
            return Types.DATE;
        }
        if (up.equals("TIME")) return Types.TIME;
        if (up.equals("BIGINT") || up.equals("INT64")) return Types.BIGINT;
        if (up.equals("INT") || up.equals("INTEGER") || up.equals("MEDIUMINT")
                || up.equals("SMALLINT") || up.equals("INT2")) return Types.INTEGER;
        if (up.equals("TINYINT") || up.equals("INT1")) {
            if (ct.contains("BOOL") || ct.contains("TINYINT(1)")) return Types.BOOLEAN;
            return Types.TINYINT;
        }
        if (up.equals("BOOLEAN") || up.equals("BOOL") || up.equals("BIT")) return Types.BOOLEAN;
        if (up.equals("DECIMAL") || up.equals("NUMERIC") || up.equals("NUMBER")) return Types.DECIMAL;
        if (up.equals("DOUBLE") || up.equals("FLOAT") || up.equals("REAL")
                || up.equals("BINARY_DOUBLE") || up.equals("BINARY_FLOAT")) return Types.DOUBLE;
        if (up.startsWith("VARCHAR") || up.startsWith("NVARCHAR") || up.startsWith("CHAR")
                || up.startsWith("NCHAR") || up.equals("CLOB") || up.equals("TEXT")
                || up.equals("LONGTEXT") || up.equals("ENUM") || up.equals("JSON")) return Types.VARCHAR;
        if (up.equals("UUID")) return Types.OTHER;
        if (up.contains("BLOB") || up.equals("LONGVARBINARY")) return Types.LONGVARBINARY;
        if (up.contains("BINARY") || up.equals("RAW") || up.equals("BYTES")) return Types.VARBINARY;
        if (up.equals("UNSIGNED")) return Types.NUMERIC;
        return Types.OTHER;
    }

    @Override
    public ResultSet getSchemas() throws SQLException {
        return getSchemas(null, null);
    }

    @Override
    public ResultSet getSchemas(String catalog, String schemaPattern) throws SQLException {
        ensureOpen();
        List<ColumnDescriptor> cols = List.of(
                col("TABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("TABLE_CATALOG", SqlTypeTag.VARCHAR));
        List<FfiRow> rows = new ArrayList<>();
        if (isOracle()) {
            query("SELECT USERNAME FROM ALL_USERS ORDER BY USERNAME", rs -> {
                String schem = rs.getString(1);
                if (!catalogMatches(catalog, schem)) return;
                if (!matchesPattern(schem, schemaPattern)) return;
                rows.add(new FfiRow(List.of(str(schem), nullValue())));
            });
        } else {
            List<String> schemas = mysqlSchemas();
            for (String schem : schemas) {
                if (!catalogMatches(catalog, schem)) continue;
                if (!matchesPattern(schem, schemaPattern)) continue;
                rows.add(new FfiRow(List.of(str(schem), nullValue())));
            }
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    private List<String> mysqlSchemas() throws SQLException {
        java.util.LinkedHashSet<String> names = new java.util.LinkedHashSet<>();
        queryStatement("SHOW DATABASES", rs -> {
            String name = rs.getString(1);
            if (name != null) {
                names.add(name);
            }
        });
        String current = connection.getSchema();
        if (current != null) {
            names.add(current);
        }
        List<String> sorted = new ArrayList<>(names);
        sorted.sort(String.CASE_INSENSITIVE_ORDER);
        return sorted;
    }

    @Override
    public ResultSet getCatalogs() throws SQLException {
        ensureOpen();
        List<ColumnDescriptor> cols = List.of(col("TABLE_CAT", SqlTypeTag.VARCHAR));
        List<FfiRow> rows = new ArrayList<>();
        if (!isOracle()) {
            for (String schem : mysqlSchemas()) {
                rows.add(new FfiRow(List.of(str(schem))));
            }
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    @Override
    public ResultSet getTableTypes() throws SQLException {
        ensureOpen();
        List<ColumnDescriptor> cols = List.of(col("TABLE_TYPE", SqlTypeTag.VARCHAR));
        List<FfiRow> rows = new ArrayList<>();
        if (!isOracle()) rows.add(new FfiRow(List.of(str("SYSTEM VIEW"))));
        rows.add(new FfiRow(List.of(str("TABLE"))));
        rows.add(new FfiRow(List.of(str("VIEW"))));
        return TrixResultSet.inMemory(null, cols, rows);
    }

    // ------------------------------------------------------------------
    // Keys and indexes
    // ------------------------------------------------------------------

    @Override
    public ResultSet getPrimaryKeys(String catalog, String schema, String table) throws SQLException {
        ensureOpen();
        List<ColumnDescriptor> cols = List.of(
                col("TABLE_CAT", SqlTypeTag.VARCHAR),
                col("TABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("TABLE_NAME", SqlTypeTag.VARCHAR),
                col("COLUMN_NAME", SqlTypeTag.VARCHAR),
                col("KEY_SEQ", SqlTypeTag.INT64),
                col("PK_NAME", SqlTypeTag.VARCHAR));
        List<FfiRow> rows = new ArrayList<>();
        if (isOracle()) {
            query(
                    "SELECT c.OWNER, c.TABLE_NAME, cc.COLUMN_NAME, cc.POSITION, c.CONSTRAINT_NAME "
                            + "FROM ALL_CONSTRAINTS c JOIN ALL_CONS_COLUMNS cc "
                            + "ON c.OWNER = cc.OWNER AND c.CONSTRAINT_NAME = cc.CONSTRAINT_NAME "
                            + "AND c.TABLE_NAME = cc.TABLE_NAME "
                            + "WHERE c.CONSTRAINT_TYPE = 'P' "
                            + "ORDER BY c.OWNER, c.TABLE_NAME, cc.POSITION",
                    rs -> {
                        String schem = rs.getString(1);
                        String tbl = rs.getString(2);
                        if (!catalogMatches(catalog, schem)) return;
                        if (!matchesExact(schem, schema)) return;
                        if (!matchesExact(tbl, table)) return;
                        rows.add(new FfiRow(List.of(
                                nullValue(),
                                str(schem),
                                str(tbl),
                                str(rs.getString(3)),
                                i64(rs.getLong(4)),
                                str(rs.getString(5)))));
                    });
        } else {
            query(
                    "SELECT tc.TABLE_SCHEMA, kcu.TABLE_NAME, kcu.COLUMN_NAME, "
                            + "kcu.ORDINAL_POSITION, tc.CONSTRAINT_NAME "
                            + "FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS tc "
                            + "JOIN INFORMATION_SCHEMA.KEY_COLUMN_USAGE kcu "
                            + "ON tc.CONSTRAINT_SCHEMA = kcu.CONSTRAINT_SCHEMA "
                            + "AND tc.CONSTRAINT_NAME = kcu.CONSTRAINT_NAME "
                            + "AND tc.TABLE_NAME = kcu.TABLE_NAME "
                            + "AND tc.TABLE_SCHEMA = kcu.TABLE_SCHEMA "
                            + "WHERE tc.CONSTRAINT_TYPE = 'PRIMARY KEY' "
                            + "ORDER BY tc.TABLE_SCHEMA, kcu.TABLE_NAME, kcu.ORDINAL_POSITION",
                    rs -> {
                        String schem = rs.getString(1);
                        String tbl = rs.getString(2);
                        if (!catalogMatches(catalog, schem)) return;
                        if (!matchesExact(schem, schema)) return;
                        if (!matchesExact(tbl, table)) return;
                        rows.add(new FfiRow(List.of(
                                str(schem),
                                str(schem),
                                str(tbl),
                                str(rs.getString(3)),
                                i64(rs.getLong(4)),
                                str(rs.getString(5)))));
                    });
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    @Override
    public ResultSet getIndexInfo(
            String catalog, String schema, String table, boolean unique, boolean approximate)
            throws SQLException {
        ensureOpen();
        if (table == null) {
            throw new SQLException("getIndexInfo requires a non-null table name", "HY000");
        }
        List<ColumnDescriptor> cols = List.of(
                col("TABLE_CAT", SqlTypeTag.VARCHAR),
                col("TABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("TABLE_NAME", SqlTypeTag.VARCHAR),
                colNn("NON_UNIQUE", SqlTypeTag.BOOL),
                col("INDEX_QUALIFIER", SqlTypeTag.VARCHAR),
                col("INDEX_NAME", SqlTypeTag.VARCHAR),
                col("TYPE", SqlTypeTag.INT64),
                col("ORDINAL_POSITION", SqlTypeTag.INT64),
                col("COLUMN_NAME", SqlTypeTag.VARCHAR),
                col("ASC_OR_DESC", SqlTypeTag.VARCHAR),
                col("CARDINALITY", SqlTypeTag.INT64),
                col("PAGES", SqlTypeTag.INT64),
                col("FILTER_CONDITION", SqlTypeTag.VARCHAR));
        List<FfiRow> rows = new ArrayList<>();
        if (isOracle()) {
            query(
                    "SELECT i.OWNER, i.TABLE_NAME, i.INDEX_NAME, i.UNIQUENESS, "
                            + "ic.COLUMN_POSITION, ic.COLUMN_NAME, ic.DESCEND "
                            + "FROM ALL_INDEXES i JOIN ALL_IND_COLUMNS ic "
                            + "ON ic.INDEX_OWNER = i.OWNER AND ic.INDEX_NAME = i.INDEX_NAME "
                            + "AND ic.TABLE_NAME = i.TABLE_NAME "
                            + "ORDER BY i.OWNER, i.TABLE_NAME, i.INDEX_NAME, ic.COLUMN_POSITION",
                    rs -> {
                        String schem = rs.getString(1);
                        String tbl = rs.getString(2);
                        if (!catalogMatches(catalog, schem)) return;
                        if (!matchesExact(schem, schema)) return;
                        if (!matchesExact(tbl, table)) return;
                        boolean isUnique = "UNIQUE".equalsIgnoreCase(rs.getString(4));
                        if (unique && !isUnique) return;
                        rows.add(new FfiRow(List.of(
                                nullValue(),
                                str(schem),
                                str(tbl),
                                bool(!isUnique),
                                str(schem),
                                str(rs.getString(3)),
                                i64(DatabaseMetaData.tableIndexOther),
                                i64(rs.getLong(5)),
                                str(rs.getString(6)),
                                "DESC".equalsIgnoreCase(rs.getString(7)) ? str("D") : str("A"),
                                nullValue(),
                                nullValue(),
                                nullValue())));
                    });
        } else {
            query(
                    "SELECT TABLE_SCHEMA, TABLE_NAME, INDEX_NAME, NON_UNIQUE, SEQ_IN_INDEX, "
                            + "COLUMN_NAME, COLLATION "
                            + "FROM INFORMATION_SCHEMA.STATISTICS "
                            + "ORDER BY TABLE_SCHEMA, TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX",
                    rs -> {
                        String schem = rs.getString(1);
                        String tbl = rs.getString(2);
                        if (!catalogMatches(catalog, schem)) return;
                        if (!matchesExact(schem, schema)) return;
                        if (!matchesExact(tbl, table)) return;
                        boolean nonUnique = rs.getLong(4) != 0L;
                        if (unique && nonUnique) return;
                        rows.add(new FfiRow(List.of(
                                str(schem),
                                str(schem),
                                str(tbl),
                                bool(nonUnique),
                                str(schem),
                                str(rs.getString(3)),
                                i64(DatabaseMetaData.tableIndexOther),
                                i64(rs.getLong(5)),
                                str(rs.getString(6)),
                                "D".equalsIgnoreCase(rs.getString(7)) ? str("D") : str("A"),
                                nullValue(),
                                nullValue(),
                                nullValue())));
                    });
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    private record ForeignKeyRow(
            String pkCat,
            String pkSchem,
            String pkTable,
            String pkColumn,
            String fkCat,
            String fkSchem,
            String fkTable,
            String fkColumn,
            int keySeq,
            int updateRule,
            int deleteRule,
            String fkName,
            String pkName,
            int deferrability) {}

    private List<ForeignKeyRow> readForeignKeys(String catalog, String schema, String table,
            boolean filterByParent, boolean filterByChild) throws SQLException {
        List<ForeignKeyRow> found = new ArrayList<>();
        if (isOracle()) {
            query(
                    "SELECT c.OWNER, c.TABLE_NAME, cc.COLUMN_NAME, cc.POSITION, "
                            + "pc.OWNER, pc.TABLE_NAME, pcc.COLUMN_NAME, "
                            + "c.CONSTRAINT_NAME, c.R_CONSTRAINT_NAME, c.DELETE_RULE, c.DEFERRABLE "
                            + "FROM ALL_CONSTRAINTS c "
                            + "JOIN ALL_CONS_COLUMNS cc ON cc.OWNER = c.OWNER "
                            + "AND cc.CONSTRAINT_NAME = c.CONSTRAINT_NAME "
                            + "AND cc.TABLE_NAME = c.TABLE_NAME "
                            + "JOIN ALL_CONSTRAINTS pc ON pc.OWNER = c.R_OWNER "
                            + "AND pc.CONSTRAINT_NAME = c.R_CONSTRAINT_NAME "
                            + "JOIN ALL_CONS_COLUMNS pcc ON pcc.OWNER = pc.OWNER "
                            + "AND pcc.CONSTRAINT_NAME = pc.CONSTRAINT_NAME "
                            + "AND pcc.POSITION = cc.POSITION "
                            + "WHERE c.CONSTRAINT_TYPE = 'R' "
                            + "ORDER BY c.OWNER, c.TABLE_NAME, c.CONSTRAINT_NAME, cc.POSITION",
                    rs -> {
                        String fkSchem = rs.getString(1);
                        String fkTable = rs.getString(2);
                        String pkSchem = rs.getString(5);
                        String pkTable = rs.getString(6);
                        if (!schemaMatchesOptional(catalog, schema, filterByParent ? pkSchem : fkSchem)) return;
                        if (filterByChild && !matchesExact(fkTable, table)) return;
                        if (filterByParent && !matchesExact(pkTable, table)) return;
                        String deleteRule = rs.getString(10);
                        String deferrable = rs.getString(11);
                        found.add(new ForeignKeyRow(
                                null,
                                pkSchem,
                                pkTable,
                                rs.getString(7),
                                null,
                                fkSchem,
                                fkTable,
                                rs.getString(3),
                                rs.getInt(4),
                                DatabaseMetaData.importedKeyNoAction,
                                mapReferentialRule(deleteRule),
                                rs.getString(8),
                                rs.getString(9),
                                deferrable != null && deferrable.toUpperCase().contains("DEFERRABLE")
                                        && !deferrable.toUpperCase().contains("NOT DEFERRABLE")
                                        ? DatabaseMetaData.importedKeyInitiallyDeferred
                                        : DatabaseMetaData.importedKeyNotDeferrable));
                    });
        } else {
            query(
                    "SELECT k.TABLE_SCHEMA, k.TABLE_NAME, k.CONSTRAINT_NAME, k.COLUMN_NAME, "
                            + "k.ORDINAL_POSITION, k.REFERENCED_TABLE_SCHEMA, k.REFERENCED_TABLE_NAME, "
                            + "k.REFERENCED_COLUMN_NAME, r.UNIQUE_CONSTRAINT_NAME, r.UPDATE_RULE, r.DELETE_RULE "
                            + "FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE k "
                            + "JOIN INFORMATION_SCHEMA.REFERENTIAL_CONSTRAINTS r "
                            + "ON r.CONSTRAINT_CATALOG = k.CONSTRAINT_CATALOG "
                            + "AND r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA "
                            + "AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND r.TABLE_NAME = k.TABLE_NAME "
                            + "WHERE k.REFERENCED_TABLE_NAME IS NOT NULL "
                            + "ORDER BY k.TABLE_SCHEMA, k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION",
                    rs -> {
                        String fkSchem = rs.getString(1);
                        String fkTable = rs.getString(2);
                        String pkSchem = rs.getString(6);
                        String pkTable = rs.getString(7);
                        if (!schemaMatchesOptional(catalog, schema, filterByParent ? pkSchem : fkSchem)) return;
                        if (filterByChild && !matchesExact(fkTable, table)) return;
                        if (filterByParent && !matchesExact(pkTable, table)) return;
                        found.add(new ForeignKeyRow(
                                pkSchem,
                                pkSchem,
                                pkTable,
                                rs.getString(8),
                                fkSchem,
                                fkSchem,
                                fkTable,
                                rs.getString(4),
                                rs.getInt(5),
                                mapReferentialRule(rs.getString(10)),
                                mapReferentialRule(rs.getString(11)),
                                rs.getString(3),
                                rs.getString(9),
                                DatabaseMetaData.importedKeyNotDeferrable));
                    });
        }
        return found;
    }

    private boolean schemaMatchesOptional(String catalog, String schema, String candidate) {
        if (!catalogMatches(catalog, candidate)) {
            return false;
        }
        if (schema == null || schema.isEmpty()) {
            return true;
        }
        return matchesExact(candidate, schema);
    }

    private static int mapReferentialRule(String rule) {
        if (rule == null) return DatabaseMetaData.importedKeyNoAction;
        return switch (rule.trim().toUpperCase()) {
            case "CASCADE" -> DatabaseMetaData.importedKeyCascade;
            case "SET NULL" -> DatabaseMetaData.importedKeySetNull;
            case "SET DEFAULT" -> DatabaseMetaData.importedKeySetDefault;
            case "RESTRICT" -> DatabaseMetaData.importedKeyRestrict;
            default -> DatabaseMetaData.importedKeyNoAction;
        };
    }

    private ResultSet foreignKeysToResult(List<ForeignKeyRow> found, boolean imported) {
        List<ColumnDescriptor> cols = List.of(
                col("PKTABLE_CAT", SqlTypeTag.VARCHAR),
                col("PKTABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("PKTABLE_NAME", SqlTypeTag.VARCHAR),
                col("PKCOLUMN_NAME", SqlTypeTag.VARCHAR),
                col("FKTABLE_CAT", SqlTypeTag.VARCHAR),
                col("FKTABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("FKTABLE_NAME", SqlTypeTag.VARCHAR),
                col("FKCOLUMN_NAME", SqlTypeTag.VARCHAR),
                col("KEY_SEQ", SqlTypeTag.INT64),
                col("UPDATE_RULE", SqlTypeTag.INT64),
                col("DELETE_RULE", SqlTypeTag.INT64),
                col("FK_NAME", SqlTypeTag.VARCHAR),
                col("PK_NAME", SqlTypeTag.VARCHAR),
                col("DEFERRABILITY", SqlTypeTag.INT64));
        Comparator<String> identifiers = Comparator.nullsFirst(String.CASE_INSENSITIVE_ORDER);
        Comparator<ForeignKeyRow> order = imported
                ? Comparator.comparing(ForeignKeyRow::pkCat, identifiers)
                        .thenComparing(ForeignKeyRow::pkSchem, identifiers)
                        .thenComparing(ForeignKeyRow::pkTable, identifiers)
                : Comparator.comparing(ForeignKeyRow::fkCat, identifiers)
                        .thenComparing(ForeignKeyRow::fkSchem, identifiers)
                        .thenComparing(ForeignKeyRow::fkTable, identifiers);
        found.sort(order.thenComparingInt(ForeignKeyRow::keySeq)
                .thenComparing(ForeignKeyRow::fkName, identifiers));
        List<FfiRow> rows = new ArrayList<>(found.size());
        for (ForeignKeyRow fk : found) {
            rows.add(new FfiRow(List.of(
                    str(fk.pkCat),
                    str(fk.pkSchem),
                    str(fk.pkTable),
                    str(fk.pkColumn),
                    str(fk.fkCat),
                    str(fk.fkSchem),
                    str(fk.fkTable),
                    str(fk.fkColumn),
                    i64(fk.keySeq),
                    i64(fk.updateRule),
                    i64(fk.deleteRule),
                    str(fk.fkName),
                    str(fk.pkName),
                    i64(fk.deferrability))));
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    @Override
    public ResultSet getImportedKeys(String catalog, String schema, String table) throws SQLException {
        ensureOpen();
        return foreignKeysToResult(readForeignKeys(catalog, schema, table, false, true), true);
    }

    @Override
    public ResultSet getExportedKeys(String catalog, String schema, String table) throws SQLException {
        ensureOpen();
        return foreignKeysToResult(readForeignKeys(catalog, schema, table, true, false), false);
    }

    @Override
    public ResultSet getCrossReference(
            String parentCatalog, String parentSchema, String parentTable,
            String foreignCatalog, String foreignSchema, String foreignTable) throws SQLException {
        ensureOpen();
        // Parent and child filters are both exact and may name different schemas.
        List<ForeignKeyRow> all = readForeignKeys(null, null, null, false, false);
        List<ForeignKeyRow> filtered = new ArrayList<>();
        for (ForeignKeyRow fk : all) {
            if (parentCatalog != null && !parentCatalog.isEmpty()
                    && (fk.pkSchem == null || !parentCatalog.equalsIgnoreCase(fk.pkSchem))) continue;
            if (parentSchema != null && !parentSchema.isEmpty()
                    && (fk.pkSchem == null || !parentSchema.equalsIgnoreCase(fk.pkSchem))) continue;
            if (parentTable != null && !parentTable.isEmpty()
                    && (fk.pkTable == null || !parentTable.equalsIgnoreCase(fk.pkTable))) continue;
            if (foreignCatalog != null && !foreignCatalog.isEmpty()
                    && (fk.fkSchem == null || !foreignCatalog.equalsIgnoreCase(fk.fkSchem))) continue;
            if (foreignSchema != null && !foreignSchema.isEmpty()
                    && (fk.fkSchem == null || !foreignSchema.equalsIgnoreCase(fk.fkSchem))) continue;
            if (foreignTable != null && !foreignTable.isEmpty()
                    && (fk.fkTable == null || !foreignTable.equalsIgnoreCase(fk.fkTable))) continue;
            filtered.add(fk);
        }
        return foreignKeysToResult(filtered, false);
    }

    @Override
    public ResultSet getTypeInfo() throws SQLException {
        ensureOpen();
        List<ColumnDescriptor> cols = List.of(
                col("TYPE_NAME", SqlTypeTag.VARCHAR),
                col("DATA_TYPE", SqlTypeTag.INT64),
                col("PRECISION", SqlTypeTag.INT64),
                col("LITERAL_PREFIX", SqlTypeTag.VARCHAR),
                col("LITERAL_SUFFIX", SqlTypeTag.VARCHAR),
                col("CREATE_PARAMS", SqlTypeTag.VARCHAR),
                col("NULLABLE", SqlTypeTag.INT64),
                col("CASE_SENSITIVE", SqlTypeTag.BOOL),
                col("SEARCHABLE", SqlTypeTag.INT64),
                col("UNSIGNED_ATTRIBUTE", SqlTypeTag.BOOL),
                col("FIXED_PREC_SCALE", SqlTypeTag.BOOL),
                col("AUTO_INCREMENT", SqlTypeTag.BOOL),
                col("LOCAL_TYPE_NAME", SqlTypeTag.VARCHAR),
                col("MINIMUM_SCALE", SqlTypeTag.INT64),
                col("MAXIMUM_SCALE", SqlTypeTag.INT64),
                col("SQL_DATA_TYPE", SqlTypeTag.INT64),
                col("SQL_DATETIME_SUB", SqlTypeTag.INT64),
                col("NUM_PREC_RADIX", SqlTypeTag.INT64));
        List<FfiRow> rows = new ArrayList<>();
        record TypeRow(String name, int jdbc, long precision, String prefix, String suffix,
                String createParams, boolean caseSensitive, long radix) {}
        TypeRow[] types = new TypeRow[]{
                new TypeRow("BOOLEAN", Types.BOOLEAN, 1L, null, null, "boolean", false, 2),
                new TypeRow("BIGINT", Types.BIGINT, 19L, null, null, null, false, 2),
                new TypeRow("DOUBLE", Types.DOUBLE, 15L, null, null, null, false, 2),
                new TypeRow("DECIMAL", Types.DECIMAL, 38L, null, null, "precision,scale", false, 10),
                new TypeRow("VARCHAR", Types.VARCHAR, 65535L, "'", "'", "length", true, 10),
                new TypeRow("VARBINARY", Types.VARBINARY, 65535L, "X'", "'", "length", false, 2),
                new TypeRow("DATE", Types.DATE, 10L, "'", "'", null, false, 2),
                new TypeRow("TIME", Types.TIME, 15L, "'", "'", null, false, 2),
                new TypeRow("TIMESTAMP", Types.TIMESTAMP, 26L, "'", "'", null, false, 2),
                new TypeRow("TIMESTAMP_WITH_TIMEZONE", Types.TIMESTAMP_WITH_TIMEZONE, 26L, "'", "'", null, false, 2),
                new TypeRow("JSON", Types.VARCHAR, 0L, null, null, null, true, 10),
                new TypeRow("UUID", Types.OTHER, 36L, "'", "'", null, false, 10),
        };
        for (TypeRow t : types) {
            rows.add(new FfiRow(List.of(
                    str(t.name()),
                    i64(t.jdbc()),
                    i64(t.precision()),
                    str(t.prefix()),
                    str(t.suffix()),
                    str(t.createParams()),
                    i64(typeNullable),
                    bool(t.caseSensitive()),
                    i64(typeSearchable),
                    bool(false),
                    bool(false),
                    bool(false),
                    str(t.name()),
                    i64(0),
                    i64(t.jdbc() == Types.DECIMAL ? 38 : 0),
                    nullValue(),
                    nullValue(),
                    i64(t.radix()))));
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    // ------------------------------------------------------------------
    // Privileges, best row identifier, and empty metadata shapes
    // ------------------------------------------------------------------

    @Override
    public ResultSet getTablePrivileges(String catalog, String schemaPattern, String tableNamePattern)
            throws SQLException {
        ensureOpen();
        List<ColumnDescriptor> cols = List.of(
                col("TABLE_CAT", SqlTypeTag.VARCHAR),
                col("TABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("TABLE_NAME", SqlTypeTag.VARCHAR),
                col("GRANTOR", SqlTypeTag.VARCHAR),
                col("GRANTEE", SqlTypeTag.VARCHAR),
                col("PRIVILEGE", SqlTypeTag.VARCHAR),
                col("IS_GRANTABLE", SqlTypeTag.VARCHAR));
        List<FfiRow> rows = new ArrayList<>();
        if (isOracle()) {
            query(
                    "SELECT TABLE_SCHEMA, TABLE_NAME, GRANTOR, GRANTEE, PRIVILEGE, GRANTABLE "
                            + "FROM ALL_TAB_PRIVS ORDER BY TABLE_SCHEMA, TABLE_NAME, GRANTEE, PRIVILEGE",
                    rs -> {
                        String schem = rs.getString(1);
                        String table = rs.getString(2);
                        if (!catalogMatches(catalog, schem)) return;
                        if (!matchesPattern(schem, schemaPattern)) return;
                        if (!matchesPattern(table, tableNamePattern)) return;
                        rows.add(new FfiRow(List.of(
                                nullValue(),
                                str(schem),
                                str(table),
                                str(rs.getString(3)),
                                str(rs.getString(4)),
                                str(rs.getString(5)),
                                str(rs.getString(6)))));
                    });
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    @Override
    public ResultSet getColumnPrivileges(
            String catalog, String schema, String table, String columnNamePattern)
            throws SQLException {
        ensureOpen();
        List<ColumnDescriptor> cols = List.of(
                col("TABLE_CAT", SqlTypeTag.VARCHAR),
                col("TABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("TABLE_NAME", SqlTypeTag.VARCHAR),
                col("COLUMN_NAME", SqlTypeTag.VARCHAR),
                col("GRANTOR", SqlTypeTag.VARCHAR),
                col("GRANTEE", SqlTypeTag.VARCHAR),
                col("PRIVILEGE", SqlTypeTag.VARCHAR),
                col("IS_GRANTABLE", SqlTypeTag.VARCHAR));
        return TrixResultSet.inMemory(null, cols, List.of());
    }

    @Override
    public ResultSet getBestRowIdentifier(
            String catalog, String schema, String table, int scope, boolean nullable)
            throws SQLException {
        ensureOpen();
        List<ColumnDescriptor> cols = List.of(
                col("SCOPE", SqlTypeTag.INT64),
                col("COLUMN_NAME", SqlTypeTag.VARCHAR),
                col("DATA_TYPE", SqlTypeTag.INT64),
                col("TYPE_NAME", SqlTypeTag.VARCHAR),
                col("COLUMN_SIZE", SqlTypeTag.INT64),
                col("BUFFER_LENGTH", SqlTypeTag.INT64),
                col("DECIMAL_DIGITS", SqlTypeTag.INT64),
                col("PSEUDO_COLUMN", SqlTypeTag.INT64));
        List<FfiRow> rows = new ArrayList<>();
        List<String> pkColumns = new ArrayList<>();
        try (ResultSet pk = getPrimaryKeys(catalog, schema, table)) {
            while (pk.next()) {
                pkColumns.add(pk.getString("COLUMN_NAME"));
            }
        }
        if (!pkColumns.isEmpty()) {
            Map<String, String[]> columnTypes = new LinkedHashMap<>();
            try (ResultSet columns = getColumns(catalog, schema, table, "%")) {
                while (columns.next()) {
                    String name = columns.getString("COLUMN_NAME");
                    if (pkColumns.contains(name)) {
                        columnTypes.put(name, new String[]{
                                columns.getString("TYPE_NAME"),
                                Long.toString(columns.getLong("DATA_TYPE")),
                                Long.toString(columns.getLong("COLUMN_SIZE")),
                                Long.toString(columns.getLong("DECIMAL_DIGITS"))
                        });
                    }
                }
            }
            for (String name : pkColumns) {
                String[] info = columnTypes.get(name);
                if (info == null) continue;
                rows.add(new FfiRow(List.of(
                        i64(bestRowSession),
                        str(name),
                        i64(Long.parseLong(info[1])),
                        str(info[0]),
                        i64(Long.parseLong(info[2])),
                        nullValue(),
                        i64(Long.parseLong(info[3])),
                        i64(bestRowNotPseudo))));
            }
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    @Override
    public ResultSet getVersionColumns(String catalog, String schema, String table) throws SQLException {
        ensureOpen();
        List<ColumnDescriptor> cols = List.of(
                col("SCOPE", SqlTypeTag.INT64),
                col("COLUMN_NAME", SqlTypeTag.VARCHAR),
                col("DATA_TYPE", SqlTypeTag.INT64),
                col("TYPE_NAME", SqlTypeTag.VARCHAR),
                col("COLUMN_SIZE", SqlTypeTag.INT64),
                col("BUFFER_LENGTH", SqlTypeTag.INT64),
                col("DECIMAL_DIGITS", SqlTypeTag.INT64),
                col("PSEUDO_COLUMN", SqlTypeTag.INT64));
        return TrixResultSet.inMemory(null, cols, List.of());
    }

    private ResultSet emptyResult() {
        return TrixResultSet.inMemory(null, List.of(), List.of());
    }

    private ResultSet emptyWithColumns(ColumnDescriptor... columns) {
        return TrixResultSet.inMemory(null, List.of(columns), List.of());
    }

    @Override
    public ResultSet getProcedures(String catalog, String schemaPattern, String procedureNamePattern)
            throws SQLException {
        ensureOpen();
        return emptyWithColumns(
                col("PROCEDURE_CAT", SqlTypeTag.VARCHAR),
                col("PROCEDURE_SCHEM", SqlTypeTag.VARCHAR),
                col("PROCEDURE_NAME", SqlTypeTag.VARCHAR),
                col("RESERVED1", SqlTypeTag.VARCHAR),
                col("RESERVED2", SqlTypeTag.VARCHAR),
                col("RESERVED3", SqlTypeTag.VARCHAR),
                col("REMARKS", SqlTypeTag.VARCHAR),
                col("PROCEDURE_TYPE", SqlTypeTag.INT64),
                col("SPECIFIC_NAME", SqlTypeTag.VARCHAR));
    }

    @Override
    public ResultSet getProcedureColumns(
            String catalog, String schemaPattern, String procedureNamePattern,
            String columnNamePattern) throws SQLException {
        ensureOpen();
        return emptyWithColumns(
                col("PROCEDURE_CAT", SqlTypeTag.VARCHAR),
                col("PROCEDURE_SCHEM", SqlTypeTag.VARCHAR),
                col("PROCEDURE_NAME", SqlTypeTag.VARCHAR),
                col("COLUMN_NAME", SqlTypeTag.VARCHAR),
                col("COLUMN_TYPE", SqlTypeTag.INT64),
                col("DATA_TYPE", SqlTypeTag.INT64),
                col("TYPE_NAME", SqlTypeTag.VARCHAR),
                col("PRECISION", SqlTypeTag.INT64),
                col("LENGTH", SqlTypeTag.INT64),
                col("SCALE", SqlTypeTag.INT64),
                col("RADIX", SqlTypeTag.INT64),
                col("NULLABLE", SqlTypeTag.INT64),
                col("REMARKS", SqlTypeTag.VARCHAR),
                col("COLUMN_DEF", SqlTypeTag.VARCHAR),
                col("SQL_DATA_TYPE", SqlTypeTag.INT64),
                col("SQL_DATETIME_SUB", SqlTypeTag.INT64),
                col("CHAR_OCTET_LENGTH", SqlTypeTag.INT64),
                col("ORDINAL_POSITION", SqlTypeTag.INT64),
                col("IS_NULLABLE", SqlTypeTag.VARCHAR),
                col("SPECIFIC_NAME", SqlTypeTag.VARCHAR));
    }

    @Override
    public ResultSet getUDTs(String catalog, String schemaPattern, String typeNamePattern, int[] types)
            throws SQLException {
        ensureOpen();
        return emptyWithColumns(
                col("TYPE_CAT", SqlTypeTag.VARCHAR),
                col("TYPE_SCHEM", SqlTypeTag.VARCHAR),
                col("TYPE_NAME", SqlTypeTag.VARCHAR),
                col("CLASS_NAME", SqlTypeTag.VARCHAR),
                col("DATA_TYPE", SqlTypeTag.INT64),
                col("REMARKS", SqlTypeTag.VARCHAR),
                col("BASE_TYPE", SqlTypeTag.INT64));
    }

    @Override
    public ResultSet getSuperTypes(String catalog, String schemaPattern, String typeNamePattern)
            throws SQLException {
        ensureOpen();
        return emptyWithColumns(
                col("TYPE_CAT", SqlTypeTag.VARCHAR),
                col("TYPE_SCHEM", SqlTypeTag.VARCHAR),
                col("TYPE_NAME", SqlTypeTag.VARCHAR),
                col("SUPERTYPE_CAT", SqlTypeTag.VARCHAR),
                col("SUPERTYPE_SCHEM", SqlTypeTag.VARCHAR),
                col("SUPERTYPE_NAME", SqlTypeTag.VARCHAR));
    }

    @Override
    public ResultSet getSuperTables(String catalog, String schemaPattern, String tableNamePattern)
            throws SQLException {
        ensureOpen();
        return emptyWithColumns(
                col("TABLE_CAT", SqlTypeTag.VARCHAR),
                col("TABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("TABLE_NAME", SqlTypeTag.VARCHAR),
                col("SUPERTABLE_NAME", SqlTypeTag.VARCHAR));
    }

    @Override
    public ResultSet getAttributes(
            String catalog, String schemaPattern, String typeNamePattern, String attributeNamePattern)
            throws SQLException {
        ensureOpen();
        return emptyWithColumns(
                col("TYPE_CAT", SqlTypeTag.VARCHAR),
                col("TYPE_SCHEM", SqlTypeTag.VARCHAR),
                col("TYPE_NAME", SqlTypeTag.VARCHAR),
                col("ATTR_NAME", SqlTypeTag.VARCHAR),
                col("DATA_TYPE", SqlTypeTag.INT64),
                col("ATTR_TYPE_NAME", SqlTypeTag.VARCHAR),
                col("ATTR_SIZE", SqlTypeTag.INT64),
                col("DECIMAL_DIGITS", SqlTypeTag.INT64),
                col("NUM_PREC_RADIX", SqlTypeTag.INT64),
                col("NULLABLE", SqlTypeTag.INT64),
                col("REMARKS", SqlTypeTag.VARCHAR),
                col("ATTR_DEF", SqlTypeTag.VARCHAR),
                col("SQL_DATA_TYPE", SqlTypeTag.INT64),
                col("SQL_DATETIME_SUB", SqlTypeTag.INT64),
                col("CHAR_OCTET_LENGTH", SqlTypeTag.INT64),
                col("ORDINAL_POSITION", SqlTypeTag.INT64),
                col("IS_NULLABLE", SqlTypeTag.VARCHAR),
                col("SCOPE_CATALOG", SqlTypeTag.VARCHAR),
                col("SCOPE_SCHEMA", SqlTypeTag.VARCHAR),
                col("SCOPE_TABLE", SqlTypeTag.VARCHAR),
                col("SOURCE_DATA_TYPE", SqlTypeTag.INT64));
    }

    @Override
    public ResultSet getClientInfoProperties() throws SQLException {
        ensureOpen();
        return emptyWithColumns(
                col("NAME", SqlTypeTag.VARCHAR),
                col("MAX_LEN", SqlTypeTag.INT64),
                col("DEFAULT_VALUE", SqlTypeTag.VARCHAR),
                col("DESCRIPTION", SqlTypeTag.VARCHAR));
    }

    @Override
    public ResultSet getFunctions(String catalog, String schemaPattern, String functionNamePattern)
            throws SQLException {
        ensureOpen();
        return emptyWithColumns(
                col("FUNCTION_CAT", SqlTypeTag.VARCHAR),
                col("FUNCTION_SCHEM", SqlTypeTag.VARCHAR),
                col("FUNCTION_NAME", SqlTypeTag.VARCHAR),
                col("REMARKS", SqlTypeTag.VARCHAR),
                col("FUNCTION_TYPE", SqlTypeTag.INT64),
                col("SPECIFIC_NAME", SqlTypeTag.VARCHAR));
    }

    @Override
    public ResultSet getFunctionColumns(
            String catalog, String schemaPattern, String functionNamePattern,
            String columnNamePattern) throws SQLException {
        ensureOpen();
        return emptyWithColumns(
                col("FUNCTION_CAT", SqlTypeTag.VARCHAR),
                col("FUNCTION_SCHEM", SqlTypeTag.VARCHAR),
                col("FUNCTION_NAME", SqlTypeTag.VARCHAR),
                col("COLUMN_NAME", SqlTypeTag.VARCHAR),
                col("COLUMN_TYPE", SqlTypeTag.INT64),
                col("DATA_TYPE", SqlTypeTag.INT64),
                col("TYPE_NAME", SqlTypeTag.VARCHAR),
                col("PRECISION", SqlTypeTag.INT64),
                col("LENGTH", SqlTypeTag.INT64),
                col("SCALE", SqlTypeTag.INT64),
                col("RADIX", SqlTypeTag.INT64),
                col("NULLABLE", SqlTypeTag.INT64),
                col("REMARKS", SqlTypeTag.VARCHAR),
                col("CHAR_OCTET_LENGTH", SqlTypeTag.INT64),
                col("ORDINAL_POSITION", SqlTypeTag.INT64),
                col("IS_NULLABLE", SqlTypeTag.VARCHAR),
                col("SPECIFIC_NAME", SqlTypeTag.VARCHAR));
    }

    @Override
    public ResultSet getPseudoColumns(
            String catalog, String schemaPattern, String tableNamePattern,
            String columnNamePattern) throws SQLException {
        ensureOpen();
        return emptyWithColumns(
                col("TABLE_CAT", SqlTypeTag.VARCHAR),
                col("TABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("TABLE_NAME", SqlTypeTag.VARCHAR),
                col("COLUMN_NAME", SqlTypeTag.VARCHAR),
                col("DATA_TYPE", SqlTypeTag.INT64),
                col("COLUMN_SIZE", SqlTypeTag.INT64),
                col("DECIMAL_DIGITS", SqlTypeTag.INT64),
                col("NUM_PREC_RADIX", SqlTypeTag.INT64),
                col("COLUMN_USAGE", SqlTypeTag.VARCHAR),
                col("REMARKS", SqlTypeTag.VARCHAR),
                col("CHAR_OCTET_LENGTH", SqlTypeTag.INT64),
                col("IS_NULLABLE", SqlTypeTag.VARCHAR));
    }

    @Override
    public <T> T unwrap(Class<T> iface) throws SQLException {
        if (iface.isInstance(this)) {
            return iface.cast(this);
        }
        throw new SQLException("Not a wrapper for " + iface.getName());
    }

    @Override
    public boolean isWrapperFor(Class<?> iface) {
        return iface.isInstance(this);
    }
}

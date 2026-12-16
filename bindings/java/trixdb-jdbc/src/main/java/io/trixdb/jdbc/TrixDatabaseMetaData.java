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
import java.sql.Types;
import java.util.ArrayList;
import java.util.List;
import java.util.Optional;

/**
 * {@link DatabaseMetaData} reporting TrixDB's true product identity and deriving
 * schema, table, column, primary key, and index metadata from the visible engine catalog.
 */
public final class TrixDatabaseMetaData implements DatabaseMetaData {
    private final TrixConnection connection;

    TrixDatabaseMetaData(TrixConnection connection) {
        this.connection = connection;
    }

    private boolean isOracle() {
        return connection.dialect() == SqlDialect.ORACLE;
    }

    @Override public Connection getConnection() { return connection; }
    @Override public String getURL() { return connection.url(); }

    @Override
    public String getUserName() throws SQLException {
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
    @Override public boolean allProceduresAreCallable() { return true; }
    @Override public boolean allTablesAreSelectable() { return true; }
    @Override public boolean nullsAreSortedHigh() { return isOracle(); }
    @Override public boolean nullsAreSortedLow() { return !isOracle(); }
    @Override public boolean nullsAreSortedAtStart() { return false; }
    @Override public boolean nullsAreSortedAtEnd() { return false; }
    @Override public boolean usesLocalFiles() { return true; }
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
    @Override public boolean supportsSchemasInProcedureCalls() { return true; }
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
    @Override public boolean supportsStoredProcedures() { return true; }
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
    @Override public int getMaxCursorNameLength() { return 128; }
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
            case Connection.TRANSACTION_READ_COMMITTED, Connection.TRANSACTION_SERIALIZABLE -> true;
            case Connection.TRANSACTION_REPEATABLE_READ -> !isOracle();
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
    @Override public boolean supportsNamedParameters() { return isOracle(); }
    @Override public boolean supportsMultipleOpenResults() { return false; }
    @Override public boolean supportsGetGeneratedKeys() { return true; }
    @Override public boolean supportsResultSetHoldability(int holdability) {
        return holdability == ResultSet.HOLD_CURSORS_OVER_COMMIT;
    }
    @Override public int getResultSetHoldability() { return ResultSet.HOLD_CURSORS_OVER_COMMIT; }
    @Override public int getSQLStateType() { return sqlStateSQL; }
    @Override public boolean locatorsUpdateCopy() { return true; }
    @Override public boolean supportsStatementPooling() { return false; }
    @Override public RowIdLifetime getRowIdLifetime() { return RowIdLifetime.ROWID_UNSUPPORTED; }
    @Override public boolean supportsStoredFunctionsUsingCallSyntax() { return false; }
    @Override public boolean autoCommitFailureClosesAllResultSets() { return false; }
    @Override public boolean generatedKeyAlwaysReturned() { return false; }

    private static ColumnDescriptor col(String name, SqlTypeTag tag) {
        return new ColumnDescriptor(name, tag, true, Optional.empty(), Optional.empty(), Optional.empty(), Optional.empty(), List.of());
    }

    private static FfiValue str(String s) {
        return s == null ? FfiValue.Null.INSTANCE : new FfiValue.Varchar(s);
    }

    private static FfiValue i64(long v) {
        return new FfiValue.Int64(v);
    }

    @Override
    public ResultSet getTables(String catalog, String schemaPattern, String tableNamePattern, String[] types)
            throws SQLException {
        List<ColumnDescriptor> cols = List.of(
                col("TABLE_CAT", SqlTypeTag.VARCHAR),
                col("TABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("TABLE_NAME", SqlTypeTag.VARCHAR),
                col("TABLE_TYPE", SqlTypeTag.VARCHAR),
                col("REMARKS", SqlTypeTag.VARCHAR),
                col("TYPE_CAT", SqlTypeTag.VARCHAR),
                col("TYPE_SCHEM", SqlTypeTag.VARCHAR),
                col("TYPE_NAME", SqlTypeTag.VARCHAR),
                col("SELF_REFERENCING_COL_NAME", SqlTypeTag.VARCHAR),
                col("REF_GENERATION", SqlTypeTag.VARCHAR));

        List<FfiRow> rows = new ArrayList<>();
        String sql = isOracle()
                ? "SELECT OWNER, TABLE_NAME, 'TABLE' AS TABLE_TYPE FROM ALL_TABLES"
                : "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE FROM INFORMATION_SCHEMA.TABLES";

        try (PreparedStatement ps = connection.prepareStatement(sql);
             ResultSet rs = ps.executeQuery()) {
            while (rs.next()) {
                String schem = rs.getString(1);
                String name = rs.getString(2);
                String rawType = rs.getString(3);
                String jdbcType = "BASE TABLE".equalsIgnoreCase(rawType) ? "TABLE" : rawType;

                if (!matchesPattern(schem, schemaPattern)) continue;
                if (!matchesPattern(name, tableNamePattern)) continue;
                if (types != null && types.length > 0 && !containsIgnoreCase(types, jdbcType)) continue;

                rows.add(new FfiRow(List.of(
                        str(isOracle() ? null : schem),
                        str(schem),
                        str(name),
                        str(jdbcType),
                        str(""),
                        FfiValue.Null.INSTANCE,
                        FfiValue.Null.INSTANCE,
                        FfiValue.Null.INSTANCE,
                        FfiValue.Null.INSTANCE,
                        FfiValue.Null.INSTANCE)));
            }
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    @Override
    public ResultSet getColumns(String catalog, String schemaPattern, String tableNamePattern, String columnNamePattern)
            throws SQLException {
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
        String sql = isOracle()
                ? "SELECT OWNER, TABLE_NAME, COLUMN_NAME, DATA_TYPE, DATA_LENGTH, DATA_PRECISION, DATA_SCALE, NULLABLE, COLUMN_ID FROM ALL_TAB_COLUMNS ORDER BY OWNER, TABLE_NAME, COLUMN_ID"
                : "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, DATA_TYPE, CHARACTER_MAXIMUM_LENGTH, NUMERIC_PRECISION, NUMERIC_SCALE, IS_NULLABLE, ORDINAL_POSITION FROM INFORMATION_SCHEMA.COLUMNS ORDER BY TABLE_SCHEMA, TABLE_NAME, ORDINAL_POSITION";

        try (PreparedStatement ps = connection.prepareStatement(sql);
             ResultSet rs = ps.executeQuery()) {
            while (rs.next()) {
                String schem = rs.getString(1);
                String table = rs.getString(2);
                String colName = rs.getString(3);
                if (!matchesPattern(schem, schemaPattern)) continue;
                if (!matchesPattern(table, tableNamePattern)) continue;
                if (!matchesPattern(colName, columnNamePattern)) continue;

                String typeName = rs.getString(4);
                long dataLen = rs.getLong(5);
                boolean lenNull = rs.wasNull();
                long precision = rs.getLong(6);
                boolean precNull = rs.wasNull();
                long scale = rs.getLong(7);
                boolean scaleNull = rs.wasNull();
                String nullableStr = rs.getString(8);
                long ordinal = rs.getLong(9);

                boolean isNullable = "Y".equalsIgnoreCase(nullableStr) || "YES".equalsIgnoreCase(nullableStr);
                int jdbcType = mapTypeNameToJdbc(typeName);
                long colSize = !precNull ? precision : (!lenNull ? dataLen : 255);

                rows.add(new FfiRow(List.of(
                        str(isOracle() ? null : schem),
                        str(schem),
                        str(table),
                        str(colName),
                        i64(jdbcType),
                        str(typeName),
                        i64(colSize),
                        FfiValue.Null.INSTANCE,
                        scaleNull ? FfiValue.Null.INSTANCE : i64(scale),
                        i64(10),
                        i64(isNullable ? columnNullable : columnNoNulls),
                        str(""),
                        FfiValue.Null.INSTANCE,
                        FfiValue.Null.INSTANCE,
                        FfiValue.Null.INSTANCE,
                        lenNull ? FfiValue.Null.INSTANCE : i64(dataLen),
                        i64(ordinal),
                        str(isNullable ? "YES" : "NO"),
                        FfiValue.Null.INSTANCE,
                        FfiValue.Null.INSTANCE,
                        FfiValue.Null.INSTANCE,
                        FfiValue.Null.INSTANCE,
                        str(""),
                        str("NO"))));
            }
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    @Override
    public ResultSet getSchemas() throws SQLException {
        return getSchemas(null, null);
    }

    @Override
    public ResultSet getSchemas(String catalog, String schemaPattern) throws SQLException {
        List<ColumnDescriptor> cols = List.of(
                col("TABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("TABLE_CATALOG", SqlTypeTag.VARCHAR));
        List<FfiRow> rows = new ArrayList<>();
        String current = connection.getSchema();
        if (matchesPattern(current, schemaPattern)) {
            rows.add(new FfiRow(List.of(str(current), FfiValue.Null.INSTANCE)));
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    @Override
    public ResultSet getCatalogs() throws SQLException {
        List<ColumnDescriptor> cols = List.of(col("TABLE_CAT", SqlTypeTag.VARCHAR));
        List<FfiRow> rows = new ArrayList<>();
        if (!isOracle()) {
            rows.add(new FfiRow(List.of(str(connection.getSchema()))));
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    @Override
    public ResultSet getTableTypes() {
        List<ColumnDescriptor> cols = List.of(col("TABLE_TYPE", SqlTypeTag.VARCHAR));
        List<FfiRow> rows = List.of(
                new FfiRow(List.of(str("TABLE"))),
                new FfiRow(List.of(str("VIEW"))));
        return TrixResultSet.inMemory(null, cols, rows);
    }

    @Override
    public ResultSet getPrimaryKeys(String catalog, String schema, String table) throws SQLException {
        List<ColumnDescriptor> cols = List.of(
                col("TABLE_CAT", SqlTypeTag.VARCHAR),
                col("TABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("TABLE_NAME", SqlTypeTag.VARCHAR),
                col("COLUMN_NAME", SqlTypeTag.VARCHAR),
                col("KEY_SEQ", SqlTypeTag.INT64),
                col("PK_NAME", SqlTypeTag.VARCHAR));
        List<FfiRow> rows = new ArrayList<>();
        String sql = isOracle()
                ? "SELECT c.OWNER, c.TABLE_NAME, cc.COLUMN_NAME, cc.POSITION, c.CONSTRAINT_NAME "
                  + "FROM ALL_CONSTRAINTS c JOIN ALL_CONS_COLUMNS cc "
                  + "ON c.OWNER = cc.OWNER AND c.CONSTRAINT_NAME = cc.CONSTRAINT_NAME "
                  + "WHERE c.CONSTRAINT_TYPE = 'P' ORDER BY cc.POSITION"
                : "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, ORDINAL_POSITION, CONSTRAINT_NAME "
                  + "FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE "
                  + "WHERE CONSTRAINT_NAME = 'PRIMARY' ORDER BY ORDINAL_POSITION";
        try (PreparedStatement ps = connection.prepareStatement(sql);
             ResultSet rs = ps.executeQuery()) {
            while (rs.next()) {
                String schem = rs.getString(1);
                String tbl = rs.getString(2);
                String colName = rs.getString(3);
                long seq = rs.getLong(4);
                String pkName = rs.getString(5);
                if (schema != null && !schema.isEmpty() && !schema.equalsIgnoreCase(schem)) continue;
                if (table != null && !table.isEmpty() && !table.equalsIgnoreCase(tbl)) continue;
                rows.add(new FfiRow(List.of(
                        str(isOracle() ? null : schem),
                        str(schem),
                        str(tbl),
                        str(colName),
                        i64(seq),
                        str(pkName))));
            }
        } catch (SQLException ignored) {
            // If dictionary view is unavailable in current schema/dialect, return empty result set
        }
        return TrixResultSet.inMemory(null, cols, rows);
    }

    @Override
    public ResultSet getIndexInfo(String catalog, String schema, String table, boolean unique, boolean approximate)
            throws SQLException {
        List<ColumnDescriptor> cols = List.of(
                col("TABLE_CAT", SqlTypeTag.VARCHAR),
                col("TABLE_SCHEM", SqlTypeTag.VARCHAR),
                col("TABLE_NAME", SqlTypeTag.VARCHAR),
                col("NON_UNIQUE", SqlTypeTag.BOOL),
                col("INDEX_QUALIFIER", SqlTypeTag.VARCHAR),
                col("INDEX_NAME", SqlTypeTag.VARCHAR),
                col("TYPE", SqlTypeTag.INT64),
                col("ORDINAL_POSITION", SqlTypeTag.INT64),
                col("COLUMN_NAME", SqlTypeTag.VARCHAR),
                col("ASC_OR_DESC", SqlTypeTag.VARCHAR),
                col("CARDINALITY", SqlTypeTag.INT64),
                col("PAGES", SqlTypeTag.INT64),
                col("FILTER_CONDITION", SqlTypeTag.VARCHAR));
        return TrixResultSet.inMemory(null, cols, List.of());
    }

    @Override
    public ResultSet getTypeInfo() {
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
        return TrixResultSet.inMemory(null, cols, List.of());
    }

    private ResultSet emptyResult() {
        return TrixResultSet.inMemory(null, List.of(), List.of());
    }

    @Override public ResultSet getProcedures(String catalog, String schemaPattern, String procedureNamePattern) { return emptyResult(); }
    @Override public ResultSet getProcedureColumns(String catalog, String schemaPattern, String procedureNamePattern, String columnNamePattern) { return emptyResult(); }
    @Override public ResultSet getColumnPrivileges(String catalog, String schema, String table, String columnNamePattern) { return emptyResult(); }
    @Override public ResultSet getTablePrivileges(String catalog, String schemaPattern, String tableNamePattern) { return emptyResult(); }
    @Override public ResultSet getBestRowIdentifier(String catalog, String schema, String table, int scope, boolean nullable) { return emptyResult(); }
    @Override public ResultSet getVersionColumns(String catalog, String schema, String table) { return emptyResult(); }
    @Override public ResultSet getImportedKeys(String catalog, String schema, String table) { return emptyResult(); }
    @Override public ResultSet getExportedKeys(String catalog, String schema, String table) { return emptyResult(); }
    @Override public ResultSet getCrossReference(String parentCatalog, String parentSchema, String parentTable, String foreignCatalog, String foreignSchema, String foreignTable) { return emptyResult(); }
    @Override public ResultSet getUDTs(String catalog, String schemaPattern, String typeNamePattern, int[] types) { return emptyResult(); }
    @Override public ResultSet getSuperTypes(String catalog, String schemaPattern, String typeNamePattern) { return emptyResult(); }
    @Override public ResultSet getSuperTables(String catalog, String schemaPattern, String tableNamePattern) { return emptyResult(); }
    @Override public ResultSet getAttributes(String catalog, String schemaPattern, String typeNamePattern, String attributeNamePattern) { return emptyResult(); }
    @Override public ResultSet getClientInfoProperties() { return emptyResult(); }
    @Override public ResultSet getFunctions(String catalog, String schemaPattern, String functionNamePattern) { return emptyResult(); }
    @Override public ResultSet getFunctionColumns(String catalog, String schemaPattern, String functionNamePattern, String columnNamePattern) { return emptyResult(); }
    @Override public ResultSet getPseudoColumns(String catalog, String schemaPattern, String tableNamePattern, String columnNamePattern) { return emptyResult(); }

    private static boolean matchesPattern(String value, String pattern) {
        if (pattern == null || pattern.equals("%")) {
            return true;
        }
        if (value == null) {
            return false;
        }
        StringBuilder regex = new StringBuilder("^");
        for (int i = 0; i < pattern.length(); i++) {
            char c = pattern.charAt(i);
            if (c == '%') regex.append(".*");
            else if (c == '_') regex.append('.');
            else if ("\\[](){}.*+?^$|".indexOf(c) >= 0) regex.append('\\').append(c);
            else regex.append(c);
        }
        regex.append('$');
        return value.toLowerCase().matches(regex.toString().toLowerCase());
    }

    private static boolean containsIgnoreCase(String[] arr, String target) {
        for (String item : arr) {
            if (item != null && item.equalsIgnoreCase(target)) {
                return true;
            }
        }
        return false;
    }

    private static int mapTypeNameToJdbc(String typeName) {
        if (typeName == null) return Types.OTHER;
        String up = typeName.toUpperCase();
        if (up.contains("BIGINT") || up.equals("INT64")) return Types.BIGINT;
        if (up.contains("INT")) return Types.INTEGER;
        if (up.contains("DECIMAL") || up.contains("NUMBER") || up.contains("NUMERIC")) return Types.DECIMAL;
        if (up.contains("DOUBLE") || up.contains("FLOAT")) return Types.DOUBLE;
        if (up.contains("BOOL") || up.equals("BIT")) return Types.BOOLEAN;
        if (up.contains("TIMESTAMP")) return Types.TIMESTAMP;
        if (up.contains("DATE")) return Types.DATE;
        if (up.contains("TIME")) return Types.TIME;
        if (up.contains("BLOB") || up.contains("BINARY") || up.contains("RAW")) return Types.VARBINARY;
        if (up.contains("CLOB") || up.contains("TEXT") || up.contains("CHAR") || up.contains("VARCHAR")) return Types.VARCHAR;
        return Types.OTHER;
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

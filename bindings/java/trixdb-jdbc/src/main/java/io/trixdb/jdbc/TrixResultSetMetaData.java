package io.trixdb.jdbc;

import io.trixdb.nativeffi.ColumnDescriptor;
import io.trixdb.nativeffi.SqlTypeTag;

import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.util.List;

/**
 * {@link ResultSetMetaData} backed by TrixDB {@link ColumnDescriptor} metadata.
 */
public final class TrixResultSetMetaData implements ResultSetMetaData {
    private final List<ColumnDescriptor> columns;

    public TrixResultSetMetaData(List<ColumnDescriptor> columns) {
        this.columns = List.copyOf(columns);
    }

    private ColumnDescriptor column(int index) throws SQLException {
        if (index < 1 || index > columns.size()) {
            throw new SQLException(
                    "Column index out of range: " + index + " (count=" + columns.size() + ")", "07009");
        }
        return columns.get(index - 1);
    }

    @Override
    public int getColumnCount() {
        return columns.size();
    }

    @Override
    public boolean isAutoIncrement(int column) throws SQLException {
        column(column);
        return false;
    }

    @Override
    public boolean isCaseSensitive(int column) throws SQLException {
        SqlTypeTag tag = column(column).typeTag();
        return tag == SqlTypeTag.VARCHAR || tag == SqlTypeTag.JSON || tag == SqlTypeTag.ENUM;
    }

    @Override
    public boolean isSearchable(int column) throws SQLException {
        column(column);
        return true;
    }

    @Override
    public boolean isCurrency(int column) throws SQLException {
        column(column);
        return false;
    }

    @Override
    public int isNullable(int column) throws SQLException {
        return column(column).nullable() ? columnNullable : columnNoNulls;
    }

    @Override
    public boolean isSigned(int column) throws SQLException {
        SqlTypeTag tag = column(column).typeTag();
        return tag == SqlTypeTag.INT64 || tag == SqlTypeTag.FLOAT64 || tag == SqlTypeTag.DECIMAL;
    }

    @Override
    public int getColumnDisplaySize(int column) throws SQLException {
        return TrixTypeCodec.defaultPrecision(column(column));
    }

    @Override
    public String getColumnLabel(int column) throws SQLException {
        return column(column).name();
    }

    @Override
    public String getColumnName(int column) throws SQLException {
        return column(column).name();
    }

    @Override
    public String getSchemaName(int column) throws SQLException {
        column(column);
        return "";
    }

    @Override
    public int getPrecision(int column) throws SQLException {
        return TrixTypeCodec.defaultPrecision(column(column));
    }

    @Override
    public int getScale(int column) throws SQLException {
        return column(column).scale().orElse(0);
    }

    @Override
    public String getTableName(int column) throws SQLException {
        column(column);
        return "";
    }

    @Override
    public String getCatalogName(int column) throws SQLException {
        column(column);
        return "";
    }

    @Override
    public int getColumnType(int column) throws SQLException {
        return TrixTypeCodec.tagToJdbcType(column(column).typeTag());
    }

    @Override
    public String getColumnTypeName(int column) throws SQLException {
        return TrixTypeCodec.tagToTypeName(column(column).typeTag());
    }

    @Override
    public boolean isReadOnly(int column) throws SQLException {
        column(column);
        return false;
    }

    @Override
    public boolean isWritable(int column) throws SQLException {
        column(column);
        return true;
    }

    @Override
    public boolean isDefinitelyWritable(int column) throws SQLException {
        column(column);
        return false;
    }

    @Override
    public String getColumnClassName(int column) throws SQLException {
        return TrixTypeCodec.tagToJavaClassName(column(column).typeTag());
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

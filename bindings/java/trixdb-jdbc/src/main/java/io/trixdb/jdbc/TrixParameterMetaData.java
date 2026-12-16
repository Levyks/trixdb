package io.trixdb.jdbc;

import io.trixdb.nativeffi.ParamMeta;
import io.trixdb.nativeffi.SqlTypeTag;

import java.sql.ParameterMetaData;
import java.sql.SQLException;
import java.util.List;

/**
 * {@link ParameterMetaData} backed by TrixDB {@link ParamMeta} descriptors.
 */
public final class TrixParameterMetaData implements ParameterMetaData {
    private final List<ParamMeta> parameters;

    public TrixParameterMetaData(List<ParamMeta> parameters) {
        this.parameters = List.copyOf(parameters);
    }

    private ParamMeta param(int index) throws SQLException {
        if (index < 1 || index > parameters.size()) {
            throw new SQLException(
                    "Parameter index out of range: " + index + " (count=" + parameters.size() + ")", "07009");
        }
        return parameters.get(index - 1);
    }

    @Override
    public int getParameterCount() {
        return parameters.size();
    }

    @Override
    public int isNullable(int param) throws SQLException {
        param(param);
        return parameterNullableUnknown;
    }

    @Override
    public boolean isSigned(int param) throws SQLException {
        SqlTypeTag tag = param(param).typeTag().orElse(null);
        return tag == SqlTypeTag.INT64 || tag == SqlTypeTag.FLOAT64 || tag == SqlTypeTag.DECIMAL;
    }

    @Override
    public int getPrecision(int param) throws SQLException {
        param(param);
        return 0;
    }

    @Override
    public int getScale(int param) throws SQLException {
        param(param);
        return 0;
    }

    @Override
    public int getParameterType(int param) throws SQLException {
        return TrixTypeCodec.tagToJdbcType(param(param).typeTag().orElse(null));
    }

    @Override
    public String getParameterTypeName(int param) throws SQLException {
        return TrixTypeCodec.tagToTypeName(param(param).typeTag().orElse(null));
    }

    @Override
    public String getParameterClassName(int param) throws SQLException {
        return TrixTypeCodec.tagToJavaClassName(param(param).typeTag().orElse(null));
    }

    @Override
    public int getParameterMode(int param) throws SQLException {
        param(param);
        return parameterModeIn;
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

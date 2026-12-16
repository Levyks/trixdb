package io.trixdb.nativeffi;

import java.util.List;

/**
 * Measurement-only access to the generated BoltFFI wire-size helpers.
 *
 * <p>Kept in the generated package so the harness reports the exact encoded
 * payload sizes without changing generated bindings or production APIs.</p>
 */
public final class BenchWire {
    private BenchWire() {}

    public static int stringSize(String value) {
        return WireSizes.string(value);
    }

    public static int paramsSize(List<FfiParam> params) {
        return WireSizes.sequence(params, FfiParam::wireSize);
    }

    public static int rowBatchSize(RowBatch batch) {
        return batch.wireSize();
    }

    public static int columnsSize(List<ColumnDescriptor> columns) {
        return WireSizes.sequence(columns, ColumnDescriptor::wireSize);
    }

    public static int paramRowsSize(List<ParamRow> rows) {
        return WireSizes.sequence(rows, ParamRow::wireSize);
    }
}

package io.trixdb.bench;

import io.trixdb.nativeffi.FfiValue;
import io.trixdb.nativeffi.RowBatch;
import io.trixdb.nativeffi.SessionOptions;
import io.trixdb.nativeffi.SqlDialect;
import io.trixdb.nativeffi.TrixCursor;
import io.trixdb.nativeffi.TrixDatabase;
import io.trixdb.nativeffi.TrixExecution;
import io.trixdb.nativeffi.TrixNative;
import io.trixdb.nativeffi.TrixSession;

import java.util.List;
import java.util.Optional;

/**
 * Fresh-JVM cold-start probe used by the B6/B8 packaging qualification.
 * External elapsed wall time is measured by the launching process.
 */
public final class ColdStartProbe {
    private ColdStartProbe() {}

    public static void main(String[] args) {
        long started = System.nanoTime();
        int abi = TrixNative.abiVersion();
        long loaded = System.nanoTime();
        try (TrixDatabase db = TrixNative.openInMemory();
             TrixSession session = db.connect(new SessionOptions(
                     SqlDialect.MY_SQL, Optional.empty(), Optional.empty(),
                     Optional.of(true), false, Optional.empty(), Optional.empty(), false))) {
            long opened = System.nanoTime();
            TrixExecution ddl = session.execute("CREATE TABLE probe(id BIGINT PRIMARY KEY, v VARCHAR(32))", List.of());
            ddl.close();
            TrixCursor cursor = session.query("SELECT 7", List.of());
            RowBatch batch = cursor.fetch(1, 65536);
            long firstRow = System.nanoTime();
            long value = -1;
            if (!batch.rows().isEmpty()) {
                FfiValue v = batch.rows().get(0).values().get(0);
                if (v instanceof FfiValue.Int64 i) {
                    value = i.value;
                }
            }
            if (value != 7) {
                throw new IllegalStateException("Unexpected probe value: " + value);
            }
            cursor.closeChecked();
            cursor.close();
            System.out.println("abi=" + abi
                    + " engine=" + TrixNative.engineVersion()
                    + " nativeLoadMs=" + millis(loaded - started)
                    + " openConnectMs=" + millis(opened - loaded)
                    + " firstQueryMs=" + millis(firstRow - opened)
                    + " totalMs=" + millis(firstRow - started));
        }
    }

    private static String millis(long nanos) {
        return String.format(java.util.Locale.ROOT, "%.3f", nanos / 1_000_000.0);
    }
}

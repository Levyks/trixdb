package io.trixdb.bench;

import com.sun.management.ThreadMXBean;
import io.trixdb.jdbc.TrixDatabaseRegistry;
import io.trixdb.jdbc.TrixTransportMetrics;
import io.trixdb.nativeffi.FfiParam;
import io.trixdb.nativeffi.FfiValue;
import io.trixdb.nativeffi.ParamRow;
import io.trixdb.nativeffi.SessionOptions;
import io.trixdb.nativeffi.SqlDialect;
import io.trixdb.nativeffi.TrixDatabase;
import io.trixdb.nativeffi.TrixExecution;
import io.trixdb.nativeffi.TrixNative;
import io.trixdb.nativeffi.TrixPrepared;
import io.trixdb.nativeffi.TrixSession;

import java.lang.management.ManagementFactory;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;
import java.util.Optional;
import java.util.UUID;

/** B6 prepared-batch crossing measurements for generated FFI and JDBC. */
public final class BatchBenchmark {
    private static final int[] BATCH_SIZES = {1, 16, 64, 512, 1024};
    private static final int ITERATIONS = 10;

    private BatchBenchmark() {}

    public static void main(String[] args) throws Exception {
        ThreadMXBean allocations = (ThreadMXBean) ManagementFactory.getThreadMXBean();
        System.out.println("mode\tbatchSize\titerations\tjniCalls\texecuteCalls\tallocBytesPerOp\telapsedNanosPerOp");
        for (int batchSize : BATCH_SIZES) {
            direct(allocations, batchSize);
            jdbc(allocations, batchSize);
        }
    }

    private static List<ParamRow> rows(long base, int count) {
        List<ParamRow> rows = new ArrayList<>(count);
        for (int i = 0; i < count; i++) {
            List<FfiParam> params = new ArrayList<>(2);
            params.add(new FfiParam(new FfiValue.Int64(base + i), Optional.empty()));
            params.add(new FfiParam(new FfiValue.Varchar("v" + (base + i)), Optional.empty()));
            rows.add(new ParamRow(params));
        }
        return rows;
    }

    private static List<ParamRow> updateRows(int batchSize) {
        List<ParamRow> rows = new ArrayList<>(batchSize);
        for (int i = 1; i <= batchSize; i++) {
            List<FfiParam> params = new ArrayList<>(2);
            params.add(new FfiParam(new FfiValue.Varchar("u" + i), Optional.empty()));
            params.add(new FfiParam(new FfiValue.Int64(i), Optional.empty()));
            rows.add(new ParamRow(params));
        }
        return rows;
    }

    private static void queueUpdate(PreparedStatement update, int batchSize) throws Exception {
        for (int i = 0; i < batchSize; i++) {
            update.setString(1, "u" + (i + 1));
            update.setLong(2, i + 1L);
            update.addBatch();
        }
    }

    private static void direct(ThreadMXBean allocations, int batchSize) throws Exception {
        try (TrixDatabase db = TrixNative.openInMemory();
             TrixSession session = db.connect(new SessionOptions(
                     SqlDialect.MY_SQL, Optional.empty(), Optional.empty(),
                     Optional.of(true), false, Optional.empty(), Optional.empty()))) {
            TrixExecution ddl = session.execute(
                    "CREATE TABLE batch_bench(id BIGINT PRIMARY KEY, label VARCHAR(32))", List.of());
            ddl.close();
            TrixPrepared seed = session.prepare("INSERT INTO batch_bench VALUES (?, ?)");
            session.executeBatchPrepared(seed, rows(1, batchSize), true, 0);
            seed.close();
            TrixPrepared update = session.prepare("UPDATE batch_bench SET label = ? WHERE id = ?");
            List<ParamRow> batch = updateRows(batchSize);
            for (int warm = 0; warm < 3; warm++) {
                session.executeBatchPrepared(update, batch, true, 0);
            }
            long allocBefore = allocations.getCurrentThreadAllocatedBytes();
            long started = System.nanoTime();
            for (int i = 0; i < ITERATIONS; i++) {
                session.executeBatchPrepared(update, batch, true, 0);
            }
            long elapsed = System.nanoTime() - started;
            long alloc = allocations.getCurrentThreadAllocatedBytes() - allocBefore;
            update.close();
            System.out.println("ffi-batch\t" + batchSize + "\t" + ITERATIONS + "\t1\t1\t"
                    + (alloc / ITERATIONS) + "\t" + (elapsed / ITERATIONS));
        }
    }

    private static void jdbc(ThreadMXBean allocations, int batchSize) throws Exception {
        String url = "jdbc:trixdb:mem:batch-" + UUID.randomUUID() + "?dialect=mysql&keepAlive=true";
        try (Connection connection = DriverManager.getConnection(url)) {
            try (Statement statement = connection.createStatement()) {
                statement.execute("CREATE TABLE batch_bench(id BIGINT PRIMARY KEY, label VARCHAR(32))");
            }
            try (PreparedStatement insert = connection.prepareStatement(
                    "INSERT INTO batch_bench VALUES (?, ?)")) {
                for (int i = 0; i < batchSize; i++) {
                    insert.setLong(1, i + 1L);
                    insert.setString(2, "v" + (i + 1));
                    insert.addBatch();
                }
                insert.executeBatch();
            }
            try (PreparedStatement update = connection.prepareStatement(
                    "UPDATE batch_bench SET label = ? WHERE id = ?")) {
                for (int warm = 0; warm < 3; warm++) {
                    queueUpdate(update, batchSize);
                    update.executeBatch();
                }
                TrixTransportMetrics.enable();
                try {
                    TrixTransportMetrics.reset();
                    long allocBefore = allocations.getCurrentThreadAllocatedBytes();
                    long started = System.nanoTime();
                    for (int i = 0; i < ITERATIONS; i++) {
                        queueUpdate(update, batchSize);
                        update.executeBatch();
                    }
                    long elapsed = System.nanoTime() - started;
                    long alloc = allocations.getCurrentThreadAllocatedBytes() - allocBefore;
                    TrixTransportMetrics.Snapshot snapshot = TrixTransportMetrics.snapshot();
                    System.out.println("jdbc-batch\t" + batchSize + "\t" + ITERATIONS + "\t"
                            + (snapshot.nativeCalls() / ITERATIONS) + "\t"
                            + (snapshot.executeCalls() / ITERATIONS) + "\t"
                            + (alloc / ITERATIONS) + "\t" + (elapsed / ITERATIONS));
                } finally {
                    TrixTransportMetrics.disable();
                }
            }
        } finally {
            TrixDatabaseRegistry.defaultRegistry().closeAll();
        }
    }
}

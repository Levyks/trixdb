package io.trixdb.bench;

import com.sun.management.ThreadMXBean;
import io.trixdb.jdbc.TrixConnection;
import io.trixdb.jdbc.TrixTransportMetrics;
import io.trixdb.nativeffi.BenchWire;
import io.trixdb.nativeffi.ColumnDescriptor;
import io.trixdb.nativeffi.FfiParam;
import io.trixdb.nativeffi.FfiValue;
import io.trixdb.nativeffi.RowBatch;
import io.trixdb.nativeffi.SessionOptions;
import io.trixdb.nativeffi.SqlDialect;
import io.trixdb.nativeffi.TrixCancelToken;
import io.trixdb.nativeffi.TrixCursor;
import io.trixdb.nativeffi.TrixDatabase;
import io.trixdb.nativeffi.TrixExecution;
import io.trixdb.nativeffi.TrixNative;
import io.trixdb.nativeffi.TrixPrepared;
import io.trixdb.nativeffi.TrixSession;

import java.lang.management.ManagementFactory;
import java.math.BigDecimal;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;
import java.util.Optional;
import java.util.UUID;

/**
 * B6 transport harness. Compares generated BoltFFI Java calls with the JDBC
 * driver over the same in-memory MySQL-dialect schema and bounded fetch sizes.
 */
public final class TransportBenchmark {
    private static final int[] ROW_COUNTS = {1, 16, 64, 512, 1024};
    private static final int[] FETCH_SIZES = {1, 16, 64, 512, 1024};
    private static final int[] WIDTHS = {5, 21};
    private static final int[] NULL_PERCENTS = {0, 50};

    private TransportBenchmark() {}

    public static void main(String[] args) throws Exception {
        boolean quick = List.of(args).contains("--quick");
        if (List.of(args).contains("--large")) {
            runLargeBoundedFetch();
            return;
        }
        ThreadMXBean allocations = allocationBean();
        System.out.println("mode\trows\twidth\tnullPct\tfetchSize\titerations\tjniCalls\tfetchCalls\tfetchedRows\tengineBytes\twireBytes\tallocBytesPerOp\telapsedNanosPerOp\tfirstRowNanos");
        int[] rowCounts = quick ? new int[] {1, 512} : ROW_COUNTS;
        int[] fetchSizes = quick ? new int[] {1, 512} : FETCH_SIZES;
        int[] widths = quick ? new int[] {5} : WIDTHS;
        int[] nullPercents = quick ? new int[] {0} : NULL_PERCENTS;
        for (int width : widths) {
            for (int nullPct : nullPercents) {
                for (int rows : rowCounts) {
                    for (int fetchSize : fetchSizes) {
                        int iterations = rows <= 64 ? 100 : 20;
                        runDirect(allocations, rows, width, nullPct, fetchSize, iterations);
                        runJdbc(allocations, rows, width, nullPct, fetchSize, iterations);
                    }
                }
            }
        }
    }

    private static ThreadMXBean allocationBean() {
        java.lang.management.ThreadMXBean bean = ManagementFactory.getThreadMXBean();
        if (!(bean instanceof ThreadMXBean allocation)) {
            throw new IllegalStateException("Thread allocated-byte measurement is unavailable");
        }
        return allocation;
    }

    private static String querySql(int width) {
        StringBuilder sql = new StringBuilder("SELECT id, a, b, c, d");
        for (int i = 5; i < width; i++) {
            sql.append(", w").append(i);
        }
        return sql.append(" FROM bench WHERE id >= ? ORDER BY id").toString();
    }

    private static String createSql(int width) {
        StringBuilder sql = new StringBuilder(
                "CREATE TABLE bench (id BIGINT PRIMARY KEY, a BIGINT, b VARCHAR(64), c DECIMAL(18,4), d DOUBLE");
        for (int i = 5; i < width; i++) {
            sql.append(", w").append(i).append(" VARCHAR(32)");
        }
        return sql.append(")").toString();
    }

    private static String insertSql(int width) {
        StringBuilder sql = new StringBuilder("INSERT INTO bench (id, a, b, c, d");
        for (int i = 5; i < width; i++) {
            sql.append(", w").append(i);
        }
        sql.append(") VALUES (?");
        for (int i = 1; i < width; i++) {
            sql.append(", ?");
        }
        return sql.append(")").toString();
    }

    private static List<FfiParam> rowParams(long id, int width, int nullPct) {
        List<FfiParam> params = new ArrayList<>(width);
        boolean nullRow = nullPct > 0 && id % 2 == 0;
        params.add(new FfiParam(new FfiValue.Int64(id), Optional.empty()));
        if (nullRow) {
            params.add(new FfiParam(FfiValue.Null.INSTANCE, Optional.of(io.trixdb.nativeffi.SqlTypeTag.INT64)));
        } else {
            params.add(new FfiParam(new FfiValue.Int64(id * 7), Optional.empty()));
        }
        params.add(nullRow
                ? new FfiParam(FfiValue.Null.INSTANCE, Optional.of(io.trixdb.nativeffi.SqlTypeTag.VARCHAR))
                : new FfiParam(new FfiValue.Varchar("row-" + id), Optional.empty()));
        params.add(nullRow
                ? new FfiParam(FfiValue.Null.INSTANCE, Optional.of(io.trixdb.nativeffi.SqlTypeTag.DECIMAL))
                : new FfiParam(new FfiValue.Decimal(BigDecimal.valueOf(id).setScale(4).toPlainString()), Optional.empty()));
        params.add(nullRow
                ? new FfiParam(FfiValue.Null.INSTANCE, Optional.of(io.trixdb.nativeffi.SqlTypeTag.FLOAT64))
                : new FfiParam(new FfiValue.Float64(id * 0.5), Optional.empty()));
        for (int i = 5; i < width; i++) {
            if (nullRow) {
                params.add(new FfiParam(FfiValue.Null.INSTANCE, Optional.of(io.trixdb.nativeffi.SqlTypeTag.VARCHAR)));
            } else {
                params.add(new FfiParam(new FfiValue.Varchar("wide-" + id + "-" + i + "-abcdefghij"), Optional.empty()));
            }
        }
        return params;
    }

    private static void runDirect(
            ThreadMXBean allocations,
            int rows,
            int width,
            int nullPct,
            int fetchSize,
            int iterations) throws Exception {
        String create = createSql(width);
        String insert = insertSql(width);
        String query = querySql(width);
        List<FfiParam> queryParams = List.of(new FfiParam(new FfiValue.Int64(1L), Optional.empty()));
        int queryRequestBytes = BenchWire.paramsSize(queryParams);
        try (TrixDatabase db = TrixNative.openInMemory();
             TrixSession session = db.connect(new SessionOptions(
                     SqlDialect.MY_SQL, Optional.empty(), Optional.empty(),
                     Optional.of(true), false, Optional.empty(), Optional.empty(), false))) {
            TrixExecution ddl = session.execute(create, List.of());
            ddl.close();
            TrixPrepared ins = session.prepare(insert);
            List<io.trixdb.nativeffi.ParamRow> batch = new ArrayList<>(rows);
            for (long id = 1; id <= rows; id++) {
                batch.add(new io.trixdb.nativeffi.ParamRow(rowParams(id, width, nullPct)));
            }
            session.executeBatchPrepared(ins, batch, true, 0);
            ins.close();
            TrixPrepared prepared = session.prepare(query);
            prepared.describe();

            long firstRowNanos = measureFirstRowDirect(session, prepared, queryParams, fetchSize);
            long[] state = new long[5];
            for (int warm = 0; warm < 3; warm++) {
                directQuery(session, prepared, queryParams, fetchSize, width, state);
            }
            java.util.Arrays.fill(state, 0L);
            long allocBefore = allocations.getCurrentThreadAllocatedBytes();
            long started = System.nanoTime();
            for (int i = 0; i < iterations; i++) {
                directQuery(session, prepared, queryParams, fetchSize, width, state);
            }
            long elapsed = System.nanoTime() - started;
            long allocUsed = allocations.getCurrentThreadAllocatedBytes() - allocBefore;
            long fetchCalls = state[0] / iterations;
            long fetchedRows = state[1] / iterations;
            long engineBytes = state[2] / iterations;
            long wireBytes = state[3] / iterations;
            // token create, query, columns, close_checked, cursor release, token release + fetches
            long jniCalls = 6 + fetchCalls;
            print("ffi", rows, width, nullPct, fetchSize, iterations, jniCalls, fetchCalls,
                    fetchedRows, engineBytes, wireBytes, allocUsed / iterations,
                    elapsed / iterations, firstRowNanos, queryRequestBytes, 0);
            prepared.close();
        }
    }

    private static long measureFirstRowDirect(
            TrixSession session,
            TrixPrepared prepared,
            List<FfiParam> params,
            int fetchSize) {
        long started = System.nanoTime();
        TrixCancelToken token = TrixNative.newCancelToken();
        TrixCursor cursor = session.queryPreparedWithCancel(token, prepared, params);
        cursor.columns();
        RowBatch batch = cursor.fetch(fetchSize, 4L * 1024L * 1024L);
        long firstRow = System.nanoTime();
        if (batch.rows().isEmpty()) {
            throw new IllegalStateException("first row probe returned no rows");
        }
        cursor.closeChecked();
        cursor.close();
        token.close();
        return firstRow - started;
    }

    private static void directQuery(
            TrixSession session,
            TrixPrepared prepared,
            List<FfiParam> params,
            int fetchSize,
            int width,
            long[] state) {
        TrixCancelToken token = TrixNative.newCancelToken();
        TrixCursor cursor = session.queryPreparedWithCancel(token, prepared, params);
        List<ColumnDescriptor> columns = cursor.columns();
        long fetchCalls = 0;
        long fetchedRows = 0;
        long engineBytes = 0;
        long wireBytes = BenchWire.paramsSize(params) + BenchWire.columnsSize(columns);
        boolean eof = false;
        long checksum = 0;
        while (!eof) {
            RowBatch batch = cursor.fetch(fetchSize, 4L * 1024L * 1024L);
            fetchCalls++;
            fetchedRows += batch.rows().size();
            engineBytes += batch.bytes();
            wireBytes += BenchWire.rowBatchSize(batch);
            for (var row : batch.rows()) {
                for (var value : row.values()) {
                    checksum += touch(value);
                }
            }
            eof = batch.eof();
        }
        cursor.closeChecked();
        cursor.close();
        token.close();
        if (checksum == Long.MIN_VALUE) {
            throw new AssertionError("unreachable checksum");
        }
        state[0] += fetchCalls;
        state[1] += fetchedRows;
        state[2] += engineBytes;
        state[3] += wireBytes;
        state[4] += fetchCalls;
    }

    private static long touch(FfiValue value) {
        if (value instanceof FfiValue.Null) return 0;
        if (value instanceof FfiValue.Int64 v) return v.value;
        if (value instanceof FfiValue.Decimal v) return v.text.length();
        if (value instanceof FfiValue.Varchar v) return v.value.length();
        if (value instanceof FfiValue.Float64 v) return Double.doubleToLongBits(v.value);
        return 1;
    }

    private static void runJdbc(
            ThreadMXBean allocations,
            int rows,
            int width,
            int nullPct,
            int fetchSize,
            int iterations) throws Exception {
        String url = "jdbc:trixdb:mem:b6-" + width + "-" + nullPct + "-" + rows + "-" + UUID.randomUUID()
                + "?dialect=mysql&keepAlive=true";
        try (Connection connection = DriverManager.getConnection(url)) {
            String create = createSql(width);
            String insert = insertSql(width);
            String query = querySql(width);
            try (Statement statement = connection.createStatement()) {
                statement.execute(create);
            }
            try (PreparedStatement seed = connection.prepareStatement(insert)) {
                for (long id = 1; id <= rows; id++) {
                    List<FfiParam> params = rowParams(id, width, nullPct);
                    for (int i = 0; i < width; i++) {
                        FfiValue value = params.get(i).value();
                        if (value instanceof FfiValue.Null) {
                            seed.setNull(i + 1, java.sql.Types.VARCHAR);
                        } else if (value instanceof FfiValue.Int64 v) {
                            seed.setLong(i + 1, v.value);
                        } else if (value instanceof FfiValue.Decimal v) {
                            seed.setBigDecimal(i + 1, new BigDecimal(v.text));
                        } else if (value instanceof FfiValue.Float64 v) {
                            seed.setDouble(i + 1, v.value);
                        } else if (value instanceof FfiValue.Varchar v) {
                            seed.setString(i + 1, v.value);
                        }
                    }
                    seed.addBatch();
                }
                seed.executeBatch();
            }
            TrixTransportMetrics.enable();
            try (PreparedStatement statement = connection.prepareStatement(query)) {
                statement.setFetchSize(fetchSize);
                statement.setLong(1, 1L);
                long firstRowNanos = measureFirstRowJdbc(statement);
                for (int warm = 0; warm < 3; warm++) {
                    jdbcQuery(statement, width);
                }
                TrixTransportMetrics.reset();
                long allocBefore = allocations.getCurrentThreadAllocatedBytes();
                long started = System.nanoTime();
                for (int i = 0; i < iterations; i++) {
                    jdbcQuery(statement, width);
                }
                long elapsed = System.nanoTime() - started;
                long allocUsed = allocations.getCurrentThreadAllocatedBytes() - allocBefore;
                TrixTransportMetrics.Snapshot snapshot = TrixTransportMetrics.snapshot();
                print("jdbc", rows, width, nullPct, fetchSize, iterations,
                        snapshot.nativeCalls() / iterations,
                        snapshot.fetchCalls() / iterations,
                        snapshot.fetchedRows() / iterations,
                        snapshot.fetchedEngineBytes() / iterations,
                        0,
                        allocUsed / iterations,
                        elapsed / iterations,
                        firstRowNanos, 0, 0);
            } finally {
                TrixTransportMetrics.disable();
            }
        } finally {
            io.trixdb.jdbc.TrixDatabaseRegistry.defaultRegistry().closeAll();
        }
    }

    private static long measureFirstRowJdbc(PreparedStatement statement) throws Exception {
        long started = System.nanoTime();
        try (ResultSet rs = statement.executeQuery()) {
            if (!rs.next()) {
                throw new IllegalStateException("first row probe returned no rows");
            }
        }
        return System.nanoTime() - started;
    }

    private static void jdbcQuery(PreparedStatement statement, int width) throws Exception {
        try (ResultSet rs = statement.executeQuery()) {
            long checksum = 0;
            while (rs.next()) {
                checksum += rs.getLong(1);
                if (rs.getObject(2) != null) checksum += rs.getLong(2);
                String b = rs.getString(3);
                if (b != null) checksum += b.length();
                BigDecimal c = rs.getBigDecimal(4);
                if (c != null) checksum += c.scale();
                if (rs.getObject(5) != null) checksum += Double.doubleToLongBits(rs.getDouble(5));
                for (int i = 6; i <= width; i++) {
                    String w = rs.getString(i);
                    if (w != null) checksum += w.length();
                }
            }
            if (checksum == Long.MIN_VALUE) {
                throw new AssertionError("unreachable checksum");
            }
        }
    }

    private static void runLargeBoundedFetch() throws Exception {
        String url = "jdbc:trixdb:mem:b6-large-" + UUID.randomUUID() + "?dialect=mysql&keepAlive=true";
        try (Connection connection = DriverManager.getConnection(url)) {
            try (Statement statement = connection.createStatement()) {
                statement.execute("CREATE TABLE lf (id BIGINT PRIMARY KEY, payload VARCHAR(32))");
            }
            try (PreparedStatement seed = connection.prepareStatement("INSERT INTO lf VALUES (?, ?)")) {
                for (int id = 1; id <= 10_000; id++) {
                    seed.setLong(1, id);
                    seed.setString(2, "payload-" + id);
                    seed.addBatch();
                }
                seed.executeBatch();
            }
            TrixTransportMetrics.enable();
            try (PreparedStatement query = connection.prepareStatement(
                    "SELECT id, payload FROM lf ORDER BY id")) {
                query.setFetchSize(512);
                TrixTransportMetrics.reset();
                int rows = 0;
                try (ResultSet rs = query.executeQuery()) {
                    while (rs.next()) {
                        rows += rs.getLong(1) > 0 && rs.getString(2) != null ? 1 : 0;
                    }
                }
                TrixTransportMetrics.Snapshot snapshot = TrixTransportMetrics.snapshot();
                System.out.println("large_rows=" + rows
                        + " fetchSize=512 fetchCalls=" + snapshot.fetchCalls()
                        + " fetchedRows=" + snapshot.fetchedRows()
                        + " engineBytes=" + snapshot.fetchedEngineBytes()
                        + " nativeCalls=" + snapshot.nativeCalls());
            } finally {
                TrixTransportMetrics.disable();
            }
        } finally {
            io.trixdb.jdbc.TrixDatabaseRegistry.defaultRegistry().closeAll();
        }
    }

    private static void print(
            String mode,
            int rows,
            int width,
            int nullPct,
            int fetchSize,
            int iterations,
            long jniCalls,
            long fetchCalls,
            long fetchedRows,
            long engineBytes,
            long wireBytes,
            long allocBytesPerOp,
            long elapsedNanosPerOp,
            long firstRowNanos,
            long requestBytes,
            long extra) {
        System.out.println(String.join("\t",
                mode,
                Integer.toString(rows),
                Integer.toString(width),
                Integer.toString(nullPct),
                Integer.toString(fetchSize),
                Integer.toString(iterations),
                Long.toString(jniCalls),
                Long.toString(fetchCalls),
                Long.toString(fetchedRows),
                Long.toString(engineBytes),
                Long.toString(wireBytes),
                Long.toString(allocBytesPerOp),
                Long.toString(elapsedNanosPerOp),
                Long.toString(firstRowNanos)));
    }
}

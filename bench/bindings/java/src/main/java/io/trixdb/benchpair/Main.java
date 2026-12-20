package io.trixdb.benchpair;

import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.*;
import java.util.Arrays;
import java.util.HashMap;
import java.util.Map;

public final class Main {
    private static final int N = 10000;

    private static int id(long i, int modulus) {
        return 1 + (int) ((i * 7919) % modulus);
    }

    private static String quote(String s) {
        return "\"" + s.replace("\\", "\\\\").replace("\"", "\\\"")
                .replace("\n", "\\n").replace("\r", "\\r").replace("\t", "\\t") + "\"";
    }

    public static void main(String[] args) throws Exception {
        Map<String, String> options = new HashMap<>();
        for (int i = 0; i < args.length; i += 2) {
            if (i + 1 >= args.length || !args[i].startsWith("--")
                    || options.put(args[i], args[i + 1]) != null) {
                throw new IllegalArgumentException("Invalid arguments");
            }
        }
        String engine = options.remove("--engine");
        String mode = options.remove("--mode");
        String workload = options.remove("--workload");
        String path = options.remove("--path");
        int warmup = Integer.parseInt(options.getOrDefault("--warmup", "-1"));
        int iterations = Integer.parseInt(options.getOrDefault("--iterations", "-1"));
        options.remove("--warmup"); options.remove("--iterations");
        if (!options.isEmpty() || warmup < 0 || iterations < 1
                || !("trixdb".equals(engine) || "sqlite".equals(engine))
                || !("memory".equals(mode) || "file".equals(mode))
                || !("point".equals(workload) || "range100".equals(workload)
                || "update_commit".equals(workload) || "batch100".equals(workload) || "native_batch100".equals(workload))) {
            throw new IllegalArgumentException("Invalid options");
        }
        boolean file = mode.equals("file");
        if (file && (path == null || !Path.of(path).isAbsolute() || Files.exists(Path.of(path)))) {
            throw new IllegalArgumentException("File mode requires an unused absolute path");
        }
        String url;
        if (engine.equals("trixdb")) {
            Class.forName("io.trixdb.jdbc.TrixDriver");
            url = file ? "jdbc:trixdb:file:" + path + "?dialect=mysql&durability=immediate"
                    : "jdbc:trixdb:mem:?dialect=mysql";
        } else {
            Class.forName("org.sqlite.JDBC");
            url = file ? "jdbc:sqlite:" + path : "jdbc:sqlite::memory:";
        }
        int[] expected = new int[N + 1];
        for (int i = 1; i <= N; i++) expected[i] = 3 * i;
        long[] samples = new long[iterations];
        long checksum = 0;
        long elapsed;
        long managedBytes = -1;
        com.sun.management.ThreadMXBean allocationBean = null;
        if ("1".equals(System.getenv("TRIXDB_BENCH_ALLOCATIONS"))) {
            var bean = java.lang.management.ManagementFactory.getPlatformMXBean(com.sun.management.ThreadMXBean.class);
            if (bean == null || !bean.isThreadAllocatedMemorySupported()) throw new UnsupportedOperationException("Thread allocation counters unavailable");
            if (!bean.isThreadAllocatedMemoryEnabled()) bean.setThreadAllocatedMemoryEnabled(true);
            allocationBean = bean;
        }
        String version;
        try (Connection c = DriverManager.getConnection(url)) {
            version = c.getMetaData().getDriverVersion();
            if (file && engine.equals("sqlite")) {
                try (Statement s = c.createStatement()) {
                    try (ResultSet r = s.executeQuery("PRAGMA journal_mode=WAL")) {
                        if (!r.next() || !"wal".equalsIgnoreCase(r.getString(1))) throw new SQLException("WAL unavailable");
                    }
                    s.execute("PRAGMA synchronous=FULL");
                    try (ResultSet r = s.executeQuery("PRAGMA synchronous")) {
                        if (!r.next() || r.getInt(1) != 2) throw new SQLException("FULL unavailable");
                    }
                }
            }
            try (Statement s = c.createStatement()) {
                s.execute("CREATE TABLE bench_items(id INTEGER PRIMARY KEY, v INTEGER NOT NULL)");
            }
            c.setAutoCommit(false);
            try (PreparedStatement insert = c.prepareStatement("INSERT INTO bench_items(id,v) VALUES (?,?)")) {
                for (int i = 1; i <= N; i++) {
                    insert.setInt(1, i); insert.setInt(2, 3 * i);
                    if (insert.executeUpdate() != 1) throw new SQLException("Seed count");
                }
            }
            c.commit();
            c.setAutoCommit(true);
            boolean write = workload.equals("update_commit") || workload.equals("batch100") || workload.equals("native_batch100");
            if (write) c.setAutoCommit(false);
            String sql = switch (workload) {
                case "point" -> "SELECT v FROM bench_items WHERE id=?";
                case "range100" -> "SELECT id,v FROM bench_items WHERE id>=? AND id<? ORDER BY id";
                default -> "UPDATE bench_items SET v=v+1 WHERE id=?";
            };
            try (PreparedStatement statement = c.prepareStatement(sql)) {
                for (int i = 0; i < warmup; i++) {
                    long actual = run(c, statement, workload, i);
                    long wanted = expectedOperation(expected, workload, i);
                    if (actual != wanted) throw new SQLException("Warmup mismatch");
                }
                long wanted = 0;
                // Compute expected results independently before timing.
                for (int i = 0; i < iterations; i++) wanted += expectedOperation(expected, workload, i);
                long allocatedBefore = allocationBean == null ? 0 : allocationBean.getCurrentThreadAllocatedBytes();
                long start = System.nanoTime();
                for (int i = 0; i < iterations; i++) {
                    long before = System.nanoTime();
                    checksum += run(c, statement, workload, i);
                    samples[i] = System.nanoTime() - before;
                }
                elapsed = System.nanoTime() - start;
                if (allocationBean != null) managedBytes = allocationBean.getCurrentThreadAllocatedBytes() - allocatedBefore;
                if (checksum != wanted) throw new SQLException("Checksum mismatch: " + checksum + " != " + wanted);
            }
            if (write) c.setAutoCommit(true);
            validate(c, expected);
        }
        if (file) {
            // Reopen without changing the expected contents.
            try (Connection c = DriverManager.getConnection(url)) { validate(c, expected); }
        }
        Arrays.sort(samples);
        System.out.println("{\"engine\":" + quote(engine) + ",\"mode\":" + quote(mode)
                + ",\"workload\":" + quote(workload) + ",\"iterations\":" + iterations
                + ",\"warmup\":" + warmup + ",\"total_ns\":" + elapsed
                + ",\"p50_ns\":" + percentile(samples, 50) + ",\"p95_ns\":" + percentile(samples, 95)
                + ",\"p99_ns\":" + percentile(samples, 99) + ",\"checksum\":" + checksum
                + ",\"managed_alloc_bytes\":" + managedBytes
                + ",\"runtime_version\":" + quote(System.getProperty("java.runtime.version"))
                + ",\"driver_version\":" + quote(version) + "}");
    }

    private static long percentile(long[] samples, int p) {
        return samples[(int) (((long) samples.length * p + 99) / 100) - 1];
    }

    private static long run(Connection c, PreparedStatement s, String workload, int i) throws SQLException {
        if (workload.equals("point")) {
            s.setInt(1, id(i, N));
            long sum = 0;
            int count = 0;
            try (ResultSet r = s.executeQuery()) {
                while (r.next()) { sum += r.getInt(1); count++; }
            }
            if (count != 1) throw new SQLException("Point row count " + count);
            return sum;
        }
        if (workload.equals("range100")) {
            int lo = id(i, 9901);
            s.setInt(1, lo); s.setInt(2, lo + 100);
            long sum = 0;
            int count = 0;
            try (ResultSet r = s.executeQuery()) {
                while (r.next()) { sum += (long) r.getInt(1) + r.getInt(2); count++; }
            }
            if (count != 100) throw new SQLException("Range row count " + count);
            return sum;
        }
        int count = workload.equals("batch100") || workload.equals("native_batch100") ? 100 : 1;
        if (workload.equals("native_batch100")) {
            for (int j = 0; j < count; j++) {
                s.setInt(1, id((long) count * i + j, N));
                s.addBatch();
            }
            int[] counts = s.executeBatch();
            if (counts.length != count) throw new SQLException("Batch count length");
            for (int n : counts) if (n != 1 && n != Statement.SUCCESS_NO_INFO) throw new SQLException("Batch count " + n);
            c.commit();
            return count;
        }
        int affected = 0;
        for (int j = 0; j < count; j++) {
            s.setInt(1, id((long) count * i + j, N));
            int n = s.executeUpdate();
            if (n != 1) { c.rollback(); throw new SQLException("Update count " + n); }
            affected += n;
        }
        c.commit();
        return affected;
    }

    private static long expectedOperation(int[] values, String workload, int i) {
        if (workload.equals("point")) return values[id(i, N)];
        if (workload.equals("range100")) {
            int lo = id(i, 9901);
            long sum = 0;
            for (int k = lo; k < lo + 100; k++) sum += (long) k + values[k];
            return sum;
        }
        int count = workload.equals("batch100") || workload.equals("native_batch100") ? 100 : 1;
        for (int j = 0; j < count; j++) values[id((long) count * i + j, N)]++;
        return count;
    }

    private static void validate(Connection c, int[] values) throws SQLException {
        try (Statement s = c.createStatement();
             ResultSet r = s.executeQuery("SELECT id,v FROM bench_items ORDER BY id")) {
            for (int i = 1; i <= N; i++) {
                if (!r.next() || r.getInt(1) != i || r.getInt(2) != values[i]) {
                    throw new SQLException("State mismatch at " + i);
                }
            }
            if (r.next()) throw new SQLException("Unexpected rows");
        }
    }
}



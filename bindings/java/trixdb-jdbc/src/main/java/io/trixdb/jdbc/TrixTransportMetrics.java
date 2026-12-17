package io.trixdb.jdbc;

import java.util.concurrent.atomic.LongAdder;

/**
 * Opt-in counters for native transport measurement (B6).
 *
 * <p>Disabled by default; when enabled it records data-path native crossings,
 * bounded fetch batches and engine-reported batch bytes. It is a measurement
 * aid, not a database state or contract.</p>
 */
public final class TrixTransportMetrics {
    private static volatile boolean enabled;
    private static final LongAdder NATIVE_CALLS = new LongAdder();
    private static final LongAdder PREPARE_CALLS = new LongAdder();
    private static final LongAdder DESCRIBE_CALLS = new LongAdder();
    private static final LongAdder EXECUTE_CALLS = new LongAdder();
    private static final LongAdder FETCH_CALLS = new LongAdder();
    private static final LongAdder FETCHED_ROWS = new LongAdder();
    private static final LongAdder FETCHED_ENGINE_BYTES = new LongAdder();
    private static final LongAdder CLOSE_CALLS = new LongAdder();

    private TrixTransportMetrics() {}

    public record Snapshot(
            long nativeCalls,
            long prepareCalls,
            long describeCalls,
            long executeCalls,
            long fetchCalls,
            long fetchedRows,
            long fetchedEngineBytes,
            long closeCalls) {}

    public static void enable() {
        enabled = true;
    }

    public static void disable() {
        enabled = false;
    }

    public static boolean isEnabled() {
        return enabled;
    }

    public static void reset() {
        NATIVE_CALLS.reset();
        PREPARE_CALLS.reset();
        DESCRIBE_CALLS.reset();
        EXECUTE_CALLS.reset();
        FETCH_CALLS.reset();
        FETCHED_ROWS.reset();
        FETCHED_ENGINE_BYTES.reset();
        CLOSE_CALLS.reset();
    }

    public static Snapshot snapshot() {
        return new Snapshot(
                NATIVE_CALLS.sum(),
                PREPARE_CALLS.sum(),
                DESCRIBE_CALLS.sum(),
                EXECUTE_CALLS.sum(),
                FETCH_CALLS.sum(),
                FETCHED_ROWS.sum(),
                FETCHED_ENGINE_BYTES.sum(),
                CLOSE_CALLS.sum());
    }

    static void nativeCall() {
        if (enabled) {
            NATIVE_CALLS.increment();
        }
    }

    static void prepareCall() {
        if (enabled) {
            NATIVE_CALLS.increment();
            PREPARE_CALLS.increment();
        }
    }

    static void describeCall() {
        if (enabled) {
            NATIVE_CALLS.increment();
            DESCRIBE_CALLS.increment();
        }
    }

    static void executeCall() {
        if (enabled) {
            NATIVE_CALLS.increment();
            EXECUTE_CALLS.increment();
        }
    }

    static void fetchCall(int rows, long engineBytes) {
        if (enabled) {
            NATIVE_CALLS.increment();
            FETCH_CALLS.increment();
            FETCHED_ROWS.add(rows);
            FETCHED_ENGINE_BYTES.add(engineBytes);
        }
    }

    static void closeCalls(int count) {
        if (enabled) {
            NATIVE_CALLS.add(count);
            CLOSE_CALLS.add(count);
        }
    }
}

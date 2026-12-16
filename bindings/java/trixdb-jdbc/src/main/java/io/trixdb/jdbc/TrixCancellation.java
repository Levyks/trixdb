package io.trixdb.jdbc;

import io.trixdb.nativeffi.TrixCancelToken;
import io.trixdb.nativeffi.TrixNative;

import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.ThreadFactory;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Per-execution cancellation and query-timeout bookkeeping.
 *
 * <p>Each execution gets its own native cancellation token. {@code cancel()}
 * only signals that token, so an idle or stale statement can never cancel a
 * different statement running on the same session. A shared daemon scheduler
 * enforces {@code Statement.setQueryTimeout} by cancelling the same token.</p>
 */
final class TrixCancellation {
    private static final ScheduledThreadPoolExecutor TIMER = createTimer();

    private TrixCancellation() {}

    private static ScheduledThreadPoolExecutor createTimer() {
        AtomicInteger sequence = new AtomicInteger(1);
        ThreadFactory factory = runnable -> {
            Thread thread = new Thread(runnable, "trixdb-jdbc-timeout-" + sequence.getAndIncrement());
            thread.setDaemon(true);
            return thread;
        };
        ScheduledThreadPoolExecutor executor = new ScheduledThreadPoolExecutor(1, factory);
        executor.setRemoveOnCancelPolicy(true);
        return executor;
    }

    static final class Scope implements AutoCloseable {
        private final TrixCancelToken token;
        private final int timeoutSeconds;
        private final AtomicBoolean closed = new AtomicBoolean();
        private final Object lock = new Object();
        private ScheduledFuture<?> timeoutTask;

        Scope(int timeoutSeconds) {
            TrixTransportMetrics.nativeCall();
            this.token = TrixNative.newCancelToken();
            this.timeoutSeconds = timeoutSeconds;
            if (timeoutSeconds > 0) {
                this.timeoutTask = TIMER.schedule(this::cancelQuietly, timeoutSeconds, TimeUnit.SECONDS);
            }
        }

        TrixCancelToken token() {
            return token;
        }

        void cancel() {
            synchronized (lock) {
                if (closed.get()) {
                    return;
                }
                try {
                    TrixTransportMetrics.nativeCall();
                    token.cancel();
                } catch (IllegalStateException ignored) {
                    // The execution already released its scope.
                }
            }
        }

        private void cancelQuietly() {
            try {
                cancel();
            } catch (RuntimeException ignored) {
                // Timeout racing completion is harmless.
            }
        }

        boolean isClosed() {
            return closed.get();
        }

        @Override
        public void close() {
            synchronized (lock) {
                if (!closed.compareAndSet(false, true)) {
                    return;
                }
                ScheduledFuture<?> task = timeoutTask;
                timeoutTask = null;
                if (task != null) {
                    task.cancel(false);
                }
                TrixTransportMetrics.nativeCall();
                token.close();
            }
        }
    }
}

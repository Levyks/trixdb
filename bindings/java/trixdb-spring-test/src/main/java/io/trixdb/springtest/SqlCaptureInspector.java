package io.trixdb.springtest;

import org.hibernate.resource.jdbc.spi.StatementInspector;

import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;

/**
 * Captures actual SQL statements emitted by Hibernate without rewriting them.
 */
public final class SqlCaptureInspector implements StatementInspector {
    private static final List<String> CAPTURED = new CopyOnWriteArrayList<>();

    public static void clear() {
        CAPTURED.clear();
    }

    public static List<String> captured() {
        return List.copyOf(CAPTURED);
    }

    @Override
    public String inspect(String sql) {
        CAPTURED.add(sql);
        return sql;
    }
}

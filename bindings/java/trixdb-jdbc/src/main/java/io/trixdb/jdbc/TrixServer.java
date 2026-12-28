package io.trixdb.jdbc;

import io.trixdb.nativeffi.TrixListener;

import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.UnknownHostException;
import java.sql.SQLException;
import java.time.Duration;
import java.util.Objects;

/** An owned network listener on an embedded database. Close it to stop admission. */
public final class TrixServer implements AutoCloseable {
    private final TrixEmbeddedDatabase owner;
    private final TrixListener listener;
    private final InetSocketAddress localAddress;

    TrixServer(TrixEmbeddedDatabase owner, TrixListener listener) throws SQLException {
        this.owner = owner;
        this.listener = listener;
        String address = listener.localAddress();
        int separator = address.lastIndexOf(':');
        try {
            if (separator < 0) throw new IllegalArgumentException("missing port");
            String host = address.substring(0, separator);
            if (host.startsWith("[") && host.endsWith("]")) {
                host = host.substring(1, host.length() - 1);
            }
            localAddress = new InetSocketAddress(InetAddress.getByName(host),
                    Integer.parseInt(address.substring(separator + 1)));
        } catch (UnknownHostException | IllegalArgumentException err) {
            throw new SQLException("Invalid native listener address: " + address, "08001", err);
        }
    }

    TrixListener listener() {
        return listener;
    }

    /** The actual bound address, including the selected port when port zero was requested. */
    public InetSocketAddress localAddress() {
        return localAddress;
    }

    /**
     * Stops this listener and gives connected clients time to finish, up to 30
     * seconds. Fails when statements still run after it.
     */
    public void shutdown(Duration grace) throws SQLException {
        Objects.requireNonNull(grace, "grace");
        if (grace.isNegative() || grace.compareTo(Duration.ofSeconds(30)) > 0) {
            throw new IllegalArgumentException("grace must be between zero and 30 seconds");
        }
        owner.closeServer(this, grace);
    }

    /** Stops this listener at once and closes the connections of its clients. Repeated calls are harmless. */
    @Override
    public void close() throws SQLException {
        owner.closeServer(this);
    }
}

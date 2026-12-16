package io.trixdb.jdbc;

import java.sql.SQLException;
import java.sql.Savepoint;

/**
 * JDBC {@link Savepoint} owned by a specific {@link TrixConnection}.
 */
public final class TrixSavepoint implements Savepoint {
    private final TrixConnection owner;
    private final Integer id;
    private final String name;
    private final String engineName;

    TrixSavepoint(TrixConnection owner, int id) {
        this.owner = owner;
        this.id = id;
        this.name = null;
        this.engineName = "TRIX_JDBC_SP_" + id;
    }

    TrixSavepoint(TrixConnection owner, String name) {
        this.owner = owner;
        this.id = null;
        this.name = name;
        this.engineName = name;
    }

    TrixConnection owner() {
        return owner;
    }

    String engineName() {
        return engineName;
    }

    @Override
    public int getSavepointId() throws SQLException {
        if (id == null) {
            throw new SQLException("Named savepoint does not have a generated ID", "22023");
        }
        return id;
    }

    @Override
    public String getSavepointName() throws SQLException {
        if (name == null) {
            throw new SQLException("Unnamed savepoint does not have a user-defined name", "22023");
        }
        return name;
    }
}

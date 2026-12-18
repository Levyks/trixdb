package io.trixdb.jdbc;

import io.trixdb.nativeffi.ErrorCode;
import io.trixdb.nativeffi.ErrorPhase;
import io.trixdb.nativeffi.RetryKind;
import io.trixdb.nativeffi.TrixError;
import org.junit.jupiter.api.Test;

import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.SQLIntegrityConstraintViolationException;
import java.sql.SQLNonTransientConnectionException;
import java.sql.SQLSyntaxErrorException;
import java.sql.SQLTransactionRollbackException;
import java.util.Optional;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertSame;

class TrixErrorMapperTest {
    private static TrixError vendor(String state, int code) {
        return new TrixError(ErrorCode.VENDOR_ERROR, state, code, RetryKind.NEVER, ErrorPhase.FETCH,
                "vendor error", Optional.empty(), Optional.empty(), new long[0]);
    }

    @Test
    void vendorErrorsTakeTheirSubclassFromTheSqlStateClass() {
        // MySQL 1690 BIGINT out of range, as the server reports it.
        SQLException overflow = TrixErrorMapper.toSqlException(vendor("22003", 1690));
        assertInstanceOf(SQLDataException.class, overflow);
        assertEquals("22003", overflow.getSQLState());
        assertEquals(1690, overflow.getErrorCode());

        assertInstanceOf(SQLIntegrityConstraintViolationException.class,
                TrixErrorMapper.toSqlException(vendor("23000", 1062)));
        assertInstanceOf(SQLSyntaxErrorException.class,
                TrixErrorMapper.toSqlException(vendor("42000", 1064)));
        assertInstanceOf(SQLTransactionRollbackException.class,
                TrixErrorMapper.toSqlException(vendor("40001", 1213)));
        assertInstanceOf(SQLNonTransientConnectionException.class,
                TrixErrorMapper.toSqlException(vendor("08S01", 1158)));
        assertInstanceOf(SQLFeatureNotSupportedException.class,
                TrixErrorMapper.toSqlException(vendor("0A000", 1235)));
    }

    @Test
    void unclassifiedVendorErrorsStayPlainSqlExceptions() {
        SQLException other = TrixErrorMapper.toSqlException(vendor("HY000", 1105));
        assertSame(SQLException.class, other.getClass());
        assertSame(SQLException.class, TrixErrorMapper.toSqlException(vendor(null, 0)).getClass());
    }
}

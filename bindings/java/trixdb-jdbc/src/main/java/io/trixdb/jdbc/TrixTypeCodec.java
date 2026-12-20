package io.trixdb.jdbc;

import io.trixdb.nativeffi.ColumnDescriptor;
import io.trixdb.nativeffi.FfiParam;
import io.trixdb.nativeffi.FfiValue;
import io.trixdb.nativeffi.SqlTypeTag;

import java.math.BigDecimal;
import java.math.BigInteger;
import java.nio.ByteBuffer;
import java.sql.Date;
import java.sql.SQLException;
import java.sql.Time;
import java.sql.Timestamp;
import java.sql.Types;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.Optional;
import java.util.UUID;

/**
 * Lossless JDBC and BoltFFI value and type conversions.
 */
public final class TrixTypeCodec {
    private static final long MICROS_PER_SECOND = 1_000_000L;
    private static final long NANOS_PER_MICRO = 1_000L;

    private TrixTypeCodec() {}

    public static SqlTypeTag sqlTypeToTag(int sqlType) {
        return switch (sqlType) {
            case Types.BIT, Types.BOOLEAN -> SqlTypeTag.BOOL;
            case Types.TINYINT, Types.SMALLINT, Types.INTEGER, Types.BIGINT -> SqlTypeTag.INT64;
            case Types.FLOAT, Types.REAL, Types.DOUBLE -> SqlTypeTag.FLOAT64;
            case Types.NUMERIC, Types.DECIMAL -> SqlTypeTag.DECIMAL;
            case Types.CHAR, Types.VARCHAR, Types.LONGVARCHAR,
                    Types.NCHAR, Types.NVARCHAR, Types.LONGNVARCHAR, Types.CLOB, Types.NCLOB -> SqlTypeTag.VARCHAR;
            case Types.BINARY, Types.VARBINARY, Types.LONGVARBINARY -> SqlTypeTag.BYTES;
            case Types.BLOB -> SqlTypeTag.BLOB;
            case Types.DATE -> SqlTypeTag.DATE_ONLY;
            case Types.TIME -> SqlTypeTag.TIME;
            case Types.TIMESTAMP -> SqlTypeTag.TIMESTAMP;
            case Types.TIMESTAMP_WITH_TIMEZONE -> SqlTypeTag.TIMESTAMP_TZ;
            default -> SqlTypeTag.VARCHAR;
        };
    }

    public static int tagToJdbcType(SqlTypeTag tag) {
        if (tag == null) {
            return Types.OTHER;
        }
        return switch (tag) {
            case BOOL -> Types.BOOLEAN;
            case INT64 -> Types.BIGINT;
            case UNSIGNED -> Types.NUMERIC;
            case FLOAT64 -> Types.DOUBLE;
            case DECIMAL -> Types.DECIMAL;
            case VARCHAR, ENUM, JSON -> Types.VARCHAR;
            case UUID -> Types.OTHER;
            case BYTES -> Types.VARBINARY;
            case BLOB -> Types.BLOB;
            case DATE, DATE_ONLY -> Types.DATE;
            case TIME -> Types.TIME;
            case TIMESTAMP, TIMESTAMP_LTZ -> Types.TIMESTAMP;
            case TIMESTAMP_TZ -> Types.TIMESTAMP_WITH_TIMEZONE;
            case INTERVAL_YM, INTERVAL_DS -> Types.OTHER;
        };
    }

    public static String tagToTypeName(SqlTypeTag tag) {
        if (tag == null) {
            return "OTHER";
        }
        return switch (tag) {
            case BOOL -> "BOOLEAN";
            case INT64 -> "BIGINT";
            case UNSIGNED -> "BIGINT UNSIGNED";
            case FLOAT64 -> "DOUBLE";
            case DECIMAL -> "DECIMAL";
            case VARCHAR -> "VARCHAR";
            case BYTES -> "VARBINARY";
            case BLOB -> "BLOB";
            case DATE, DATE_ONLY -> "DATE";
            case TIME -> "TIME";
            case TIMESTAMP -> "TIMESTAMP";
            case TIMESTAMP_TZ -> "TIMESTAMP WITH TIME ZONE";
            case TIMESTAMP_LTZ -> "TIMESTAMP WITH LOCAL TIME ZONE";
            case INTERVAL_YM -> "INTERVAL YEAR TO MONTH";
            case INTERVAL_DS -> "INTERVAL DAY TO SECOND";
            case JSON -> "JSON";
            case UUID -> "UUID";
            case ENUM -> "ENUM";
        };
    }

    public static String tagToJavaClassName(SqlTypeTag tag) {
        if (tag == null) {
            return Object.class.getName();
        }
        return switch (tag) {
            case BOOL -> Boolean.class.getName();
            case INT64 -> Long.class.getName();
            case UNSIGNED, DECIMAL -> BigDecimal.class.getName();
            case FLOAT64 -> Double.class.getName();
            case VARCHAR, ENUM, JSON -> String.class.getName();
            case UUID -> UUID.class.getName();
            case BYTES, BLOB -> byte[].class.getName();
            case DATE, DATE_ONLY -> Date.class.getName();
            case TIME -> Time.class.getName();
            case TIMESTAMP, TIMESTAMP_LTZ -> Timestamp.class.getName();
            case TIMESTAMP_TZ -> OffsetDateTime.class.getName();
            case INTERVAL_YM, INTERVAL_DS -> String.class.getName();
        };
    }

    public static int defaultPrecision(ColumnDescriptor col) {
        if (col.precision().isPresent()) {
            return col.precision().get();
        }
        if (col.maxLen().isPresent()) {
            return col.maxLen().get();
        }
        return switch (col.typeTag()) {
            case BOOL -> 1;
            case INT64 -> 19;
            case UNSIGNED -> 20;
            case FLOAT64 -> 15;
            case DECIMAL -> 38;
            case DATE, DATE_ONLY -> 10;
            case TIME -> 15;
            case TIMESTAMP, TIMESTAMP_TZ, TIMESTAMP_LTZ -> 26;
            case UUID -> 36;
            default -> 255;
        };
    }

    public static FfiParam nullParam(int sqlType) {
        return new FfiParam(FfiValue.Null.INSTANCE, Optional.of(sqlTypeToTag(sqlType)));
    }

    public static FfiParam untypedNullParam() {
        return new FfiParam(FfiValue.Null.INSTANCE, Optional.empty());
    }

    public static FfiParam toParam(Object x, Integer targetSqlType) throws SQLException {
        if (x == null) {
            return targetSqlType != null ? nullParam(targetSqlType) : untypedNullParam();
        }
        Optional<SqlTypeTag> hint = Optional.empty();
        if (x instanceof Boolean b) {
            return new FfiParam(new FfiValue.Bool(b), hint);
        }
        if (x instanceof Byte b) {
            return new FfiParam(new FfiValue.Int64(b.longValue()), hint);
        }
        if (x instanceof Short s) {
            return new FfiParam(new FfiValue.Int64(s.longValue()), hint);
        }
        if (x instanceof Integer i) {
            return new FfiParam(new FfiValue.Int64(i.longValue()), hint);
        }
        if (x instanceof Long l) {
            return new FfiParam(new FfiValue.Int64(l), hint);
        }
        if (x instanceof Float f) {
            return new FfiParam(new FfiValue.Float64(f.doubleValue()), hint);
        }
        if (x instanceof Double d) {
            return new FfiParam(new FfiValue.Float64(d), hint);
        }
        if (x instanceof BigDecimal bd) {
            return new FfiParam(new FfiValue.Decimal(bd.toPlainString()), hint);
        }
        if (x instanceof BigInteger bi) {
            return new FfiParam(new FfiValue.Decimal(bi.toString()), hint);
        }
        if (x instanceof String s) {
            return new FfiParam(new FfiValue.Varchar(s), hint);
        }
        if (x instanceof Character c) {
            return new FfiParam(new FfiValue.Varchar(c.toString()), hint);
        }
        if (x instanceof byte[] bytes) {
            return new FfiParam(new FfiValue.Bytes(bytes.clone()), hint);
        }
        if (x instanceof UUID uuid) {
            if (targetSqlType != null && sqlTypeToTag(targetSqlType) == SqlTypeTag.VARCHAR
                    && targetSqlType != Types.OTHER) {
                return new FfiParam(new FfiValue.Varchar(uuid.toString()), hint);
            }
            byte[] bytes = ByteBuffer.allocate(16)
                    .putLong(uuid.getMostSignificantBits())
                    .putLong(uuid.getLeastSignificantBits())
                    .array();
            return new FfiParam(new FfiValue.Uuid(bytes), hint);
        }
        if (x instanceof Date d) {
            return new FfiParam(new FfiValue.Timestamp(localDateToMicros(d.toLocalDate())), hint);
        }
        if (x instanceof LocalDate ld) {
            return new FfiParam(new FfiValue.Timestamp(localDateToMicros(ld)), hint);
        }
        if (x instanceof Time t) {
            return new FfiParam(new FfiValue.Time(t.toLocalTime().toNanoOfDay() / NANOS_PER_MICRO), hint);
        }
        if (x instanceof LocalTime lt) {
            return new FfiParam(new FfiValue.Time(lt.toNanoOfDay() / NANOS_PER_MICRO), hint);
        }
        if (x instanceof Timestamp ts) {
            return new FfiParam(new FfiValue.Timestamp(localDateTimeToMicros(ts.toLocalDateTime())), hint);
        }
        if (x instanceof LocalDateTime ldt) {
            return new FfiParam(new FfiValue.Timestamp(localDateTimeToMicros(ldt)), hint);
        }
        if (x instanceof OffsetDateTime odt) {
            long utcMicros = instantToMicros(odt.toInstant());
            short offsetMin = (short) (odt.getOffset().getTotalSeconds() / 60);
            return new FfiParam(new FfiValue.TimestampTz(utcMicros, offsetMin), hint);
        }
        if (x instanceof Instant inst) {
            return new FfiParam(new FfiValue.Timestamp(instantToMicros(inst)), hint);
        }
        if (x instanceof Enum<?> e) {
            return new FfiParam(new FfiValue.Varchar(e.name()), hint);
        }
        throw new SQLException("Unsupported parameter value type: " + x.getClass().getName(), "22000");
    }

    public static long localDateToMicros(LocalDate date) {
        return date.atStartOfDay().toEpochSecond(ZoneOffset.UTC) * MICROS_PER_SECOND;
    }

    public static long localDateTimeToMicros(LocalDateTime dt) {
        return dt.toEpochSecond(ZoneOffset.UTC) * MICROS_PER_SECOND + (dt.getNano() / NANOS_PER_MICRO);
    }

    public static long instantToMicros(Instant instant) {
        return instant.getEpochSecond() * MICROS_PER_SECOND + (instant.getNano() / NANOS_PER_MICRO);
    }

    public static Instant microsToInstant(long micros) {
        long secs = Math.floorDiv(micros, MICROS_PER_SECOND);
        long remMicros = Math.floorMod(micros, MICROS_PER_SECOND);
        return Instant.ofEpochSecond(secs, remMicros * NANOS_PER_MICRO);
    }

    public static LocalDateTime microsToLocalDateTime(long micros) {
        return LocalDateTime.ofInstant(microsToInstant(micros), ZoneOffset.UTC);
    }

    public static LocalDate microsToLocalDate(long micros) {
        return microsToLocalDateTime(micros).toLocalDate();
    }

    public static LocalTime microsToLocalTime(long micros) {
        long dayMicros = Math.floorMod(micros, 86_400_000_000L);
        return LocalTime.ofNanoOfDay(dayMicros * NANOS_PER_MICRO);
    }

    static UUID toUuid(FfiValue.Uuid uuid) {
        ByteBuffer bytes = ByteBuffer.wrap(uuid.value);
        return new UUID(bytes.getLong(), bytes.getLong());
    }

    public static Object toJavaObject(FfiValue value, SqlTypeTag typeTag) {
        if (value == null || value instanceof FfiValue.Null) {
            return null;
        }
        if (value instanceof FfiValue.Bool b) {
            return b.value;
        }
        if (value instanceof FfiValue.Int64 i) {
            return i.value;
        }
        if (value instanceof FfiValue.Float64 f) {
            return f.value;
        }
        if (value instanceof FfiValue.Decimal d) {
            return new BigDecimal(d.text);
        }
        if (value instanceof FfiValue.Varchar s) {
            return s.value;
        }
        if (value instanceof FfiValue.Uuid uuid) {
            return toUuid(uuid);
        }
        if (value instanceof FfiValue.Bytes b) {
            return b.value.clone();
        }
        if (value instanceof FfiValue.Timestamp ts) {
            if (typeTag == SqlTypeTag.DATE || typeTag == SqlTypeTag.DATE_ONLY) {
                return Date.valueOf(microsToLocalDate(ts.micros));
            }
            return Timestamp.valueOf(microsToLocalDateTime(ts.micros));
        }
        if (value instanceof FfiValue.TimestampTz tz) {
            ZoneOffset offset = ZoneOffset.ofTotalSeconds(tz.offsetMinutes * 60);
            return OffsetDateTime.ofInstant(microsToInstant(tz.utcMicros), offset);
        }
        if (value instanceof FfiValue.Time t) {
            return Time.valueOf(microsToLocalTime(t.micros));
        }
        if (value instanceof FfiValue.IntervalYm ym) {
            return ym.months + " months";
        }
        if (value instanceof FfiValue.IntervalDs ds) {
            return ds.micros + " us";
        }
        return value.toString();
    }
}

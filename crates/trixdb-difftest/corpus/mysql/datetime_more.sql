# MySQL 8.4 corpus: temporal precision, rounding, modes, zones, bounds and binds.

-- case: datetime_fsp_rounding
-- setup: CREATE TABLE dt_fsp (a DATETIME(3), b DATETIME(6))
-- setup: INSERT INTO dt_fsp VALUES ('2024-01-01 00:00:00.1235', '2024-01-01 00:00:00.9999995')
SELECT a, b FROM dt_fsp
-- differential
-- end

-- case: timestamp_fsp_roundtrip
-- setup: CREATE TABLE ts_fsp (t TIMESTAMP(6))
-- setup: INSERT INTO ts_fsp VALUES ('2024-03-05 10:20:30.123456')
SELECT t FROM ts_fsp
-- differential
-- end

-- case: time_extended_hours_and_fraction
-- setup: CREATE TABLE tm_ext (t TIME(6))
-- setup: INSERT INTO tm_ext VALUES ('838:59:59.000000'), ('-838:59:59.000000'), ('00:00:00.500000')
SELECT t FROM tm_ext ORDER BY t + 0
-- differential
-- end

-- case: time_out_of_range_rejected
-- setup: CREATE TABLE tm_bad (t TIME)
INSERT INTO tm_bad VALUES ('839:00:00')
-- differential
-- end

-- case: leap_boundary_arithmetic
SELECT DATE_ADD('2024-02-28', INTERVAL 1 DAY), DATE_SUB('2023-03-01', INTERVAL 1 DAY), DATEDIFF('2024-03-01', '2024-02-28')
-- differential
-- end

-- case: week_modes
SELECT WEEK('2024-01-01', 0), WEEK('2024-01-01', 1), WEEK('2024-01-01', 2), WEEK('2024-01-01', 3), WEEKOFYEAR('2024-01-01'), YEARWEEK('2024-01-01', 1)
-- differential
-- end

-- case: date_format_extra_elements
SELECT DATE_FORMAT('2024-03-05 14:07:09', '%D %j %U %u %V %v %X %x %T %f')
-- differential
-- end

-- case: str_to_date_formats
SELECT STR_TO_DATE('2024-03-05', '%Y-%m-%d'), STR_TO_DATE('not a date', '%Y-%m-%d'), STR_TO_DATE('05.03.2024', '%d.%m.%Y')
-- differential
-- end

-- case: timestampadd_units
SELECT TIMESTAMPADD(MICROSECOND, 1, '2024-01-01 00:00:00'), TIMESTAMPADD(WEEK, 2, '2024-01-01'), TIMESTAMPADD(QUARTER, 1, '2024-01-01')
-- differential
-- end

-- case: timestampdiff_units_negative
SELECT TIMESTAMPDIFF(MICROSECOND, '2024-01-01 00:00:00', '2024-01-01 00:00:01'), TIMESTAMPDIFF(YEAR, '2024-01-01', '2023-01-01')
-- differential
-- end

-- case: default_current_timestamp_column
-- setup: CREATE TABLE dt_dflt (id INT, at DATETIME DEFAULT CURRENT_TIMESTAMP)
-- setup: INSERT INTO dt_dflt (id) VALUES (1)
SELECT at IS NOT NULL FROM dt_dflt
-- differential
-- end

-- case: time_zone_session_offset
-- setup: SET time_zone = '+02:00'
SELECT @@time_zone, @@session.time_zone
-- differential
-- end

-- case: convert_tz_function
SELECT CONVERT_TZ('2024-03-05 10:00:00', 'UTC', '+02:00')
-- differential
-- end

-- case: convert_tz_named_zone
SELECT CONVERT_TZ('2024-03-10 01:30:00', 'UTC', 'America/New_York')
-- differential
-- end

-- case: now_precision_argument
-- clock: 0, 1
SELECT NOW(6), CURRENT_TIMESTAMP(3)
-- differential
-- end

-- case: curtime_curdate_functions
SELECT CURTIME() IS NOT NULL, CURDATE() IS NOT NULL, CURRENT_TIMESTAMP() IS NOT NULL, UTC_TIMESTAMP() IS NOT NULL
-- differential
-- end

-- case: date_interval_operator_addition
SELECT '2024-01-01' + INTERVAL 1 DAY, DATE '2024-01-01' + INTERVAL 2 MONTH, '2024-01-01' - INTERVAL 1 DAY
-- differential
-- end

-- case: last_day_leap_year
SELECT LAST_DAY('2024-02-01'), LAST_DAY('2023-02-01')
-- differential
-- end

-- case: maketime_extended
SELECT MAKETIME(12, 30, 45), MAKETIME(100, 0, 0)
-- differential
-- end

-- case: timestamp_boundaries
SELECT TIMESTAMP '1970-01-01 00:00:01', TIMESTAMP '2038-01-19 03:14:07'
-- differential
-- end

-- case: date_part_on_time_string
SELECT YEAR('10:20:30'), MONTH('10:20:30'), DAY('10:20:30')
-- differential
-- end

-- case: extract_composite_units
SELECT EXTRACT(YEAR_MONTH FROM '2024-03-05'), EXTRACT(DAY_MINUTE FROM '2024-03-05 10:20:30'), EXTRACT(MICROSECOND FROM '2024-03-05 10:20:30.123456')
-- differential
-- end

-- case: bind_int_roundtrip
-- bind: int 41
-- bind: int 5
SELECT ? + 1, ? * 2
-- differential
-- end

-- case: bind_null_and_int
-- bind: null
-- bind: int 5
SELECT ? IS NULL, ? + 1
-- differential
-- end

-- case: bind_bytes_hex
-- bind: bytes 00ff41
-- bind: bytes 00ff41
SELECT HEX(?), LENGTH(?)
-- differential
-- end

-- case: bind_date_and_datetime
-- bind: date 2024-03-05 10:20:30
-- bind: date 2024-03-05 10:20:30
SELECT CAST(? AS DATE), CAST(? AS DATETIME)
-- differential
-- end

-- case: bind_float_decimal_compare
-- bind: float 1.5
-- bind: str 1.50
-- bind: float 2.5
SELECT ? = ?, ? + 0
-- differential
-- end

-- case: bind_string_collation_compare
-- bind: str A
-- bind: str a
-- bind: str A
-- bind: str a
SELECT ? = ?, ? COLLATE utf8mb4_0900_as_cs = ?
-- differential
-- end

# Ported from dbsaci tests/corpus/time_zones.sql by review/oracle/tools/port_corpus.py.

-- fixture: CREATE TABLE tz_corpus (id NUMBER(10) PRIMARY KEY, ts TIMESTAMP WITH TIME ZONE, plain TIMESTAMP)
-- fixture: INSERT INTO tz_corpus VALUES (1, TIMESTAMP '2026-06-15 12:00:00 +00:00', TIMESTAMP '2026-06-15 12:00:00')

-- case: sessiontimezone_defaults_to_utc
-- source: time_zones::sessiontimezone_defaults_to_utc
SELECT SESSIONTIMEZONE FROM dual
-- expect:
+00:00
-- end

-- case: dbtimezone_is_utc
-- source: time_zones::dbtimezone_is_utc
SELECT DBTIMEZONE FROM dual
-- expect:
+00:00
-- end

-- case: alter_session_set_time_zone_region
-- source: time_zones::alter_session_set_time_zone_region
-- setup: ALTER SESSION SET TIME_ZONE = 'America/Sao_Paulo'
SELECT SESSIONTIMEZONE FROM dual
-- expect:
America/Sao_Paulo
-- end

-- case: alter_session_set_time_zone_offset
-- source: time_zones::alter_session_set_time_zone_offset
-- setup: ALTER SESSION SET TIME_ZONE = '-05:00'
SELECT SESSIONTIMEZONE FROM dual
-- expect:
-05:00
-- end

-- case: timestamptz_rendered_in_session_zone
-- source: time_zones::timestamptz_rendered_in_session_zone
# known-gap (mariadb): tracked in expected-failures.mariadb — MariaDB has no TIMESTAMP WITH TIME ZONE type
-- setup: ALTER SESSION SET TIME_ZONE = 'America/Sao_Paulo'
SELECT TO_CHAR(ts, 'YYYY-MM-DD HH24:MI TZH:TZM') FROM tz_corpus WHERE id = 1
-- expect:
2026-06-15 09:00 -03:00
-- end

-- case: timestamptz_binary_value_follows_session_zone
-- source: time_zones::timestamptz_binary_value_follows_session_zone
# known-gap (mariadb): tracked in expected-failures.mariadb — MariaDB has no TIMESTAMP WITH TIME ZONE type
-- setup: ALTER SESSION SET TIME_ZONE = 'America/Sao_Paulo'
SELECT TO_CHAR(ts, 'HH24:MI') FROM tz_corpus WHERE id = 1
-- expect:
09:00
-- end

-- case: timestamptz_offset_zone
-- source: time_zones::timestamptz_offset_zone
# known-gap (mariadb): tracked in expected-failures.mariadb — MariaDB has no TIMESTAMP WITH TIME ZONE type
-- setup: ALTER SESSION SET TIME_ZONE = '-05:00'
SELECT TO_CHAR(ts, 'HH24:MI') FROM tz_corpus WHERE id = 1
-- expect:
07:00
-- end

-- case: plain_timestamp_is_not_shifted
-- source: time_zones::plain_timestamp_is_not_shifted
-- setup: ALTER SESSION SET TIME_ZONE = 'America/Sao_Paulo'
SELECT TO_CHAR(plain, 'YYYY-MM-DD HH24:MI') FROM tz_corpus WHERE id = 1
-- expect:
2026-06-15 12:00
-- end

# The raw column value (binary TIMESTAMP WITH TIME ZONE decode), not a
# server-side TO_CHAR — exercises the wire-encoding path directly. The UTC
# instant carries the session zone's offset (client renders `utc + offset`).

# ported-from: sybil/tests/corpus/types.sql
# port-note: fixture/setup/teardown scaffolding has been mechanically converted from PostgreSQL spelling to Oracle dialect where required.
# Wire-level type fidelity: how PostgreSQL result types come back across TTC.
# NUMBER values arrive base-100 encoded and are rendered here as decimal text.


-- case: small_integer
# source: sybil:types::small_integer
SELECT CAST(7 AS SMALLINT) FROM DUAL
-- expect:
7
-- end


-- case: regular_integer
# source: sybil:types::regular_integer
SELECT CAST(70000 AS INTEGER) FROM DUAL
-- expect:
70000
-- end



-- case: negative_integer
# source: sybil:types::negative_integer
SELECT CAST(-12345 AS INTEGER) FROM DUAL
-- expect:
-12345
-- end


-- case: zero
# source: sybil:types::zero
SELECT 0 FROM DUAL
-- expect:
0
-- end


-- case: numeric_decimal
# source: sybil:types::numeric_decimal
SELECT CAST(123.45 AS NUMERIC(10, 2)) FROM DUAL
-- expect:
123.45
-- end


-- case: numeric_negative_decimal
# source: sybil:types::numeric_negative_decimal
SELECT CAST(-0.5 AS NUMERIC(10, 2)) FROM DUAL
-- expect:
-0.5
-- end


-- case: double_precision
# source: sybil:types::double_precision
SELECT CAST(1.25 AS DOUBLE PRECISION) FROM DUAL
-- expect:
1.25
-- end


-- case: real
# source: sybil:types::real
SELECT CAST(2.5 AS REAL) FROM DUAL
-- expect:
2.5
-- end



-- case: ascii_text_roundtrip
# source: sybil:types::ascii_text_roundtrip
SELECT 'plain ascii text 123' FROM DUAL
-- expect:
plain ascii text 123
-- end

# DbSaci sends a zero-length VARCHAR field, which oracle-rs surfaces as NULL.
# This happens to match Oracle's own '' IS NULL rule.


-- case: null_number
# source: sybil:types::null_number
SELECT CAST(NULL AS NUMERIC) FROM DUAL
-- expect:
NULL
-- end



-- case: date_type
# source: sybil:types::date_type
# adaptation: Pinned NLS_DATE_FORMAT for the string-to-DATE cast.
-- setup: ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'
SELECT CAST('2024-02-29' AS DATE) FROM DUAL
-- expect:
2024-02-29
-- end


-- case: timestamp_type
# source: sybil:types::timestamp_type
# adaptation: Pinned NLS_TIMESTAMP_FORMAT for the string-to-TIMESTAMP cast.
-- setup: ALTER SESSION SET NLS_TIMESTAMP_FORMAT = 'YYYY-MM-DD HH24:MI:SS'
SELECT CAST('2024-02-29 13:14:15' AS TIMESTAMP) FROM DUAL
-- expect:
2024-02-29 13:14:15
-- end



-- case: multi_column_mixed_types
# source: sybil:types::multi_column_mixed_types
SELECT id, name, team_id FROM people WHERE id = 1
-- expect:
1 | Ada | 1
-- end


-- case: non_ascii_latin_roundtrip
# source: sybil:types::non_ascii_latin_roundtrip
SELECT 'café résumé naïve' FROM DUAL
-- expect:
café résumé naïve
-- end


-- case: non_ascii_cyrillic_roundtrip
# source: sybil:types::non_ascii_cyrillic_roundtrip
SELECT 'Привет мир' FROM DUAL
-- expect:
Привет мир
-- end

# NCHAR / NVARCHAR2 collapse to VARCHAR2; UTF-8 values round-trip exactly.

-- case: nvarchar2_declared_column_roundtrip
# source: sybil:types::nvarchar2_declared_column_roundtrip
-- setup: CREATE TABLE nvc_demo (id NUMBER, v NVARCHAR2(30))
-- setup: INSERT INTO nvc_demo (id, v) VALUES (1, 'Cyrillic Привет')
SELECT v FROM nvc_demo WHERE id = 1
-- expect:
Cyrillic Привет
-- end


-- case: emoji_roundtrip
# source: sybil:types::emoji_roundtrip
SELECT 'ok 🚀 done' FROM DUAL
-- expect:
ok 🚀 done
-- end


-- case: length_counts_characters_not_bytes
# source: sybil:types::length_counts_characters_not_bytes
SELECT LENGTH('café') FROM DUAL
-- expect:
4
-- end


-- case: clob_column_roundtrip
# source: sybil:types::clob_column_roundtrip
-- setup: CREATE TABLE clob_demo (id NUMBER, body CLOB)
-- setup: INSERT INTO clob_demo (id, body) VALUES (1, 'a fairly long clob body that exceeds a few words')
SELECT body FROM clob_demo
-- expect:
a fairly long clob body that exceeds a few words
-- end


-- case: number_negative_scale_roundtrip
# source: sybil:types::number_negative_scale_roundtrip
SELECT CAST(-9999.99 AS NUMBER(10,2)) FROM DUAL
-- expect:
-9999.99
-- end

# --- Probes: 7-byte Oracle DATE encoding drops sub-second precision and time
# zone; a zero-length VARCHAR field is indistinguishable from NULL anywhere in
# the row, not just as a lone column.


-- case: timestamp_fractional_seconds_preserved
# source: sybil:types::timestamp_fractional_seconds_preserved
SELECT TO_CHAR(TIMESTAMP '2024-02-29 13:14:15.123456', 'HH24:MI:SS.FF6') FROM DUAL
-- expect:
13:14:15.123456
-- end

# The result path now emits the native 11-byte Oracle TIMESTAMP (7-byte DATE +
# 4-byte big-endian nanoseconds), so sub-second precision survives without a
# TO_CHAR round trip.

-- case: timestamp_native_fractional_seconds
# source: sybil:types::timestamp_native_fractional_seconds
SELECT CAST(TIMESTAMP '2024-02-29 13:14:15.123456' AS TIMESTAMP) FROM DUAL
-- expect:
2024-02-29 13:14:15.123456
-- end


-- case: timestamp_native_millis
# source: sybil:types::timestamp_native_millis
SELECT CAST(TIMESTAMP '2001-09-11 08:46:00.500' AS TIMESTAMP) FROM DUAL
-- expect:
2001-09-11 08:46:00.5
-- end

# TIMESTAMP WITH TIME ZONE result column: native 13-byte form (11-byte TIMESTAMP
# + `+00:00` tz bytes, since PostgreSQL stores TIMESTAMPTZ as UTC). The point of
# the case is that the sub-second component now survives on a TSTZ column
# instead of being truncated to the 7-byte DATE.

-- case: timestamptz_native_subsecond_survives
# source: sybil:types::timestamptz_native_subsecond_survives
SELECT CAST(TIMESTAMP '2024-06-01 07:00:00.25' AS TIMESTAMP WITH TIME ZONE) FROM DUAL
-- expect:
2024-06-01 07:00:00.25
-- end

# A column *declared* BINARY_FLOAT / BINARY_DOUBLE is delivered in the native
# IEEE wire form (types 100 / 101), recovered via a describe-time catalog lookup
# on the `dbsaci.binary_*` domains — verified end-to-end by the python-oracledb
# probe (`clients/python/probe.py`: `DB_TYPE_BINARY_DOUBLE` + exact value).
# oracle-rs 0.1.7 mis-decodes a BINARY_DOUBLE result column (its own tests only
# cover the raw encode/decode functions, never a describe+row from a server), so
# there is no corpus case for the declared-column path. What the corpus *can*
# lock in is the other half: a computed double (Oracle returns NUMBER for
# POWER/SQRT/AVG/…) must NOT be promoted to BINARY_DOUBLE.

-- case: computed_double_stays_number
# source: sybil:types::computed_double_stays_number
SELECT POWER(2, 10) FROM DUAL
-- expect:
1024
-- end

# KNOWN GAP: a TIMESTAMP literal carrying an offset is TIMESTAMP WITH TIME ZONE
# in Oracle but plain TIMESTAMP (offset ignored) in PostgreSQL; DbSaci has no
# TSTZ wire encoding to carry the original offset back.

-- case: timestamptz_keeps_offset
# source: sybil:types::timestamptz_keeps_offset
# known-gap (mariadb): tracked in expected-failures.mariadb — MariaDB has no zone-aware datetime type
SELECT TO_CHAR(TIMESTAMP '2024-06-01 12:00:00 +05:00', 'HH24:MI TZH:TZM') FROM DUAL
-- expect:
12:00 +05:00
-- end


-- case: timestamptz_value_not_shifted_to_utc
# source: sybil:types::timestamptz_value_not_shifted_to_utc
# known-gap (mariadb): tracked in expected-failures.mariadb — MariaDB has no zone-aware datetime type
SELECT TO_CHAR(CAST(TIMESTAMP '2024-06-01 12:00:00 +05:00' AS TIMESTAMP), 'HH24:MI') FROM DUAL
-- expect:
12:00
-- end

# Oracle's '' IS NULL, so the middle column comes back NULL — in every position,
# not just as a lone column.

-- case: empty_string_between_populated_columns
# source: sybil:types::empty_string_between_populated_columns
SELECT 'a', CAST('' AS VARCHAR2(4)), 'c' FROM DUAL
-- expect:
a | NULL | c
-- end


-- case: null_and_empty_in_same_projection_are_both_null
# source: sybil:types::null_and_empty_in_same_projection_are_both_null
SELECT NVL(CAST('' AS VARCHAR2(4)), 'E'), NVL(CAST(NULL AS VARCHAR2(4)), 'N') FROM DUAL
-- expect:
E | N
-- end


-- case: date_year_below_1000
# source: sybil:types::date_year_below_1000
SELECT TO_CHAR(DATE '0042-01-01', 'YYYY-MM-DD') FROM DUAL
-- expect:
0042-01-01
-- end


-- case: rowid_pseudocolumn_is_stable_within_query
# source: sybil:types::rowid_pseudocolumn_is_stable_within_query
# known-gap (mariadb): expected-failures.mariadb — no ROWID (no id-column shim)
SELECT COUNT(DISTINCT ROWID) FROM people WHERE id <= 4
-- expect:
4
-- end


-- case: rowid_round_trips_for_refetch
# source: sybil:types::rowid_round_trips_for_refetch
# known-gap (mariadb): expected-failures.mariadb — no ROWID (no id-column shim)
SELECT name FROM people WHERE ROWID = (SELECT ROWID FROM people WHERE id = 3)
-- expect:
Linus
-- end



-- case: dbms_lob_getlength
# source: sybil:types::dbms_lob_getlength
# adaptation: Replaced invalid CAST-to-CLOB with canonical TO_CLOB for DBMS_LOB.GETLENGTH.
SELECT DBMS_LOB.GETLENGTH(TO_CLOB('hello world')) FROM DUAL
-- expect:
11
-- end


-- case: dbms_lob_substr
# source: sybil:types::dbms_lob_substr
# adaptation: Replaced invalid CAST-to-CLOB with canonical TO_CLOB for DBMS_LOB.SUBSTR.
SELECT DBMS_LOB.SUBSTR(TO_CLOB('abcdefgh'), 3, 2) FROM DUAL
-- expect:
bcd
-- end


-- case: dbms_lob_instr
# source: sybil:types::dbms_lob_instr
# adaptation: Replaced invalid CAST-to-CLOB with canonical TO_CLOB for DBMS_LOB.INSTR.
SELECT DBMS_LOB.INSTR(TO_CLOB('abcdeabcde'), 'cd', 4) FROM DUAL
-- expect:
8
-- end

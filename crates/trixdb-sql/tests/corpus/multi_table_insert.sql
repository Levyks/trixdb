# ported-from: sybil/tests/corpus/multi_table_insert.sql
# port-note: fixture/setup/teardown scaffolding has been mechanically converted from PostgreSQL spelling to Oracle dialect where required.
# INSERT ALL / INSERT FIRST: Oracle's multi-table and conditional inserts,
# common in data-warehouse load routines.

-- fixture: CREATE TABLE mti_a (id NUMBER, v VARCHAR2(255))
-- fixture: CREATE TABLE mti_b (id NUMBER, v VARCHAR2(255))


-- case: insert_all_unconditional
# source: sybil:multi_table_insert::insert_all_unconditional
-- setup: TRUNCATE mti_a
-- setup: INSERT ALL INTO mti_a (id, v) VALUES (1, 'x') INTO mti_a (id, v) VALUES (2, 'y') SELECT 1 FROM DUAL
SELECT id, v FROM mti_a ORDER BY id
-- expect:
1 | x
2 | y
-- end


-- case: insert_all_two_rows_land
# source: sybil:multi_table_insert::insert_all_two_rows_land
-- setup: TRUNCATE mti_a
-- setup: INSERT ALL INTO mti_a (id, v) VALUES (1, 'x') INTO mti_a (id, v) VALUES (2, 'y') SELECT 1 FROM DUAL
SELECT count(*) FROM mti_a
-- expect:
2
-- end


-- case: insert_all_into_two_tables
# source: sybil:multi_table_insert::insert_all_into_two_tables
-- setup: TRUNCATE mti_a
-- setup: TRUNCATE mti_b
-- setup: INSERT ALL INTO mti_a (id, v) VALUES (id, v) INTO mti_b (id, v) VALUES (id, v) SELECT 7 AS id, 'z' AS v FROM DUAL
SELECT (SELECT count(*) FROM mti_a) + (SELECT count(*) FROM mti_b) FROM DUAL
-- expect:
2
-- end


-- case: insert_first_conditional
# source: sybil:multi_table_insert::insert_first_conditional
-- setup: TRUNCATE mti_a
-- setup: TRUNCATE mti_b
-- setup: INSERT FIRST WHEN id <= 2 THEN INTO mti_a (id, v) VALUES (id, v) ELSE INTO mti_b (id, v) VALUES (id, v) SELECT LEVEL AS id, 'r' AS v FROM dual CONNECT BY LEVEL <= 4
SELECT count(*) FROM mti_a
-- expect:
2
-- end


-- case: insert_all_from_select
# source: sybil:multi_table_insert::insert_all_from_select
-- setup: TRUNCATE mti_a
-- setup: INSERT ALL INTO mti_a (id, v) VALUES (id, name) SELECT id, name FROM people WHERE team_id = 1
SELECT count(*) FROM mti_a
-- expect:
2
-- end

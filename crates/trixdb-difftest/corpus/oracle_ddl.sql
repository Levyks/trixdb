# Ported from dbsaci tests/corpus/oracle_ddl.sql by review/oracle/tools/port_corpus.py.


-- case: create_table_with_oracle_types
-- source: oracle_ddl::create_table_with_oracle_types
CREATE TABLE ddl_types (id NUMBER(10) PRIMARY KEY, label VARCHAR2(30) NOT NULL, note CLOB, created_at DATE DEFAULT SYSDATE)
-- rowcount: 0
-- end

-- case: oracle_typed_table_accepts_insert
-- source: oracle_ddl::oracle_typed_table_accepts_insert
-- setup: CREATE TABLE ddl_ins (id NUMBER(10) PRIMARY KEY, label VARCHAR2(30) NOT NULL, note CLOB)
INSERT INTO ddl_ins (id, label, note) VALUES (1, 'schema row', 'long text body')
-- rowcount: 1
-- end

-- case: oracle_typed_table_roundtrips_values
-- source: oracle_ddl::oracle_typed_table_roundtrips_values
-- clock: ddl_rt.created_at
-- setup: CREATE TABLE ddl_rt (id NUMBER(10) PRIMARY KEY, label VARCHAR2(30) NOT NULL, note CLOB, created_at DATE DEFAULT SYSDATE)
-- setup: INSERT INTO ddl_rt (id, label, note) VALUES (1, 'schema row', 'long text body')
SELECT id, label, note FROM ddl_rt
-- expect:
1 | schema row | long text body
-- end

-- case: number_column_reports_as_number
-- source: oracle_ddl::number_column_reports_as_number
-- setup: CREATE TABLE ddl_num (n NUMBER(10))
-- setup: INSERT INTO ddl_num (n) VALUES (42)
SELECT n + 1 FROM ddl_num
-- expect:
43
-- end

-- case: date_default_populates
-- source: oracle_ddl::date_default_populates
-- clock: ddl_def.created_at
-- setup: CREATE TABLE ddl_def (id NUMBER PRIMARY KEY, created_at DATE DEFAULT SYSDATE)
-- setup: INSERT INTO ddl_def (id) VALUES (1)
SELECT COUNT(*) FROM ddl_def WHERE created_at IS NOT NULL
-- expect:
1
-- end

# Oracle DATE is second-precision date+time; a DATE column must not truncate
# to midnight the way PostgreSQL date would.

-- case: date_column_keeps_time_of_day
-- source: oracle_ddl::date_column_keeps_time_of_day
-- setup: CREATE TABLE ddl_date_time (id NUMBER, tv DATE)
-- setup: INSERT INTO ddl_date_time (id, tv) VALUES (1, TIMESTAMP '2022-08-11 03:10:20')
-- setup: INSERT INTO ddl_date_time (id, tv) VALUES (2, TIMESTAMP '2022-08-11 06:10:20')
SELECT id, TO_CHAR(tv, 'YYYY-MM-DD HH24:MI:SS') FROM ddl_date_time ORDER BY id
-- expect:
1 | 2022-08-11 03:10:20
2 | 2022-08-11 06:10:20
-- end

# NOT NULL ENABLE / NOT NULL DISABLE — Oracle's constraint-state suffix on an
# inline column constraint. PostgreSQL has no such keyword; it must be stripped.

-- case: not_null_enable_inline_constraint
-- source: oracle_ddl::not_null_enable_inline_constraint
-- setup: CREATE TABLE ddl_nn_enable (id NUMBER, code VARCHAR2(32) NOT NULL ENABLE, note VARCHAR2(16) NOT NULL DISABLE)
-- setup: INSERT INTO ddl_nn_enable (id, code, note) VALUES (1, 'abc', 'n')
SELECT code, note FROM ddl_nn_enable WHERE id = 1
-- expect:
abc | n
-- end

-- case: create_then_drop
-- source: oracle_ddl::create_then_drop
-- setup: CREATE TABLE ddl_drop (id NUMBER)
DROP TABLE ddl_drop
-- rowcount: 0
-- end

-- case: varchar2_length_enforced
-- source: oracle_ddl::varchar2_length_enforced
-- setup: CREATE TABLE ddl_len (label VARCHAR2(4))
INSERT INTO ddl_len (label) VALUES ('toolong')
-- error: ORA-12899
-- end

-- case: varchar2_char_semantics_length
-- source: oracle_ddl::varchar2_char_semantics_length
-- setup: CREATE TABLE cs_demo (a VARCHAR2(5 CHAR), b VARCHAR2(5 BYTE))
-- setup: INSERT INTO cs_demo (a, b) VALUES ('hi', 'yo')
SELECT a || b FROM cs_demo
-- expect:
hiyo
-- end

-- case: timestamp_with_precision
-- source: oracle_ddl::timestamp_with_precision
-- setup: CREATE TABLE ts_demo (t TIMESTAMP(6))
-- setup: INSERT INTO ts_demo (t) VALUES (TIMESTAMP '2024-01-02 03:04:05')
SELECT TO_CHAR(t, 'YYYY-MM-DD HH24:MI:SS') FROM ts_demo
-- expect:
2024-01-02 03:04:05
-- end

-- case: number_star_is_float
-- source: oracle_ddl::number_star_is_float
-- setup: CREATE TABLE num_star (n NUMBER)
-- setup: INSERT INTO num_star (n) VALUES (3.14159)
SELECT n FROM num_star
-- expect:
3.14159
-- end

-- case: default_on_null
-- source: oracle_ddl::default_on_null
-- setup: CREATE TABLE don_demo (id NUMBER, v VARCHAR2(10) DEFAULT ON NULL 'dflt' NOT NULL)
-- setup: INSERT INTO don_demo (id) VALUES (1)
SELECT v FROM don_demo
-- expect:
dflt
-- end

-- case: virtual_column
-- source: oracle_ddl::virtual_column
-- setup: CREATE TABLE vc_demo (price NUMBER, qty NUMBER, total NUMBER GENERATED ALWAYS AS (price * qty) VIRTUAL)
-- setup: INSERT INTO vc_demo (price, qty) VALUES (10, 3)
SELECT total FROM vc_demo
-- expect:
30
-- end

-- case: add_column
-- source: oracle_ddl::add_column
-- setup: CREATE TABLE alt_demo (id NUMBER)
-- setup: ALTER TABLE alt_demo ADD (label VARCHAR2(20) DEFAULT 'x')
-- setup: INSERT INTO alt_demo (id) VALUES (1)
SELECT label FROM alt_demo
-- expect:
x
-- end

-- case: modify_column_type
-- source: oracle_ddl::modify_column_type
-- setup: CREATE TABLE mod_demo (n VARCHAR2(5))
-- setup: ALTER TABLE mod_demo MODIFY (n VARCHAR2(50))
-- setup: INSERT INTO mod_demo (n) VALUES ('a much longer value now')
SELECT LENGTH(n) FROM mod_demo
-- expect:
23
-- end

-- case: create_table_as_select
-- source: oracle_ddl::create_table_as_select
-- setup: CREATE TABLE ctas_demo AS SELECT id, name FROM people WHERE team_id = 2
SELECT name FROM ctas_demo
-- expect:
Linus
-- end

-- case: composite_primary_key
-- source: oracle_ddl::composite_primary_key
-- setup: CREATE TABLE cpk (a NUMBER, b NUMBER, CONSTRAINT cpk_pk PRIMARY KEY (a, b))
-- setup: INSERT INTO cpk (a, b) VALUES (1, 1)
INSERT INTO cpk (a, b) VALUES (1, 1)
-- error: ORA-00001
-- end

-- case: comment_on_column
-- source: oracle_ddl::comment_on_column
-- setup: CREATE TABLE com_demo (x NUMBER)
COMMENT ON COLUMN com_demo.x IS 'the x'
-- rowcount: 0
-- end

-- case: materialized_view_build_and_refresh
-- source: oracle_ddl::materialized_view_build_and_refresh
-- setup: CREATE MATERIALIZED VIEW ddl_mv AS SELECT id, name FROM people WHERE team_id = 1
-- setup: BEGIN DBMS_MVIEW.REFRESH('DDL_MV'); END;
SELECT name FROM ddl_mv ORDER BY id
-- expect:
Ada
Grace
-- end

-- case: rename_column
-- source: oracle_ddl::rename_column
-- setup: CREATE TABLE rename_demo (old_name VARCHAR2(20))
-- setup: INSERT INTO rename_demo (old_name) VALUES ('kept')
-- setup: ALTER TABLE rename_demo RENAME COLUMN old_name TO new_name
SELECT new_name FROM rename_demo
-- expect:
kept
-- end

-- case: drop_parenthesised_columns
-- source: oracle_ddl::drop_parenthesised_columns
-- setup: CREATE TABLE drop_cols_demo (id NUMBER, obsolete_a VARCHAR2(10), obsolete_b VARCHAR2(10))
-- setup: ALTER TABLE drop_cols_demo DROP (obsolete_a, obsolete_b)
-- setup: INSERT INTO drop_cols_demo (id) VALUES (7)
SELECT id FROM drop_cols_demo
-- expect:
7
-- end

-- case: set_unused_hides_columns
-- source: oracle_ddl::set_unused_hides_columns
-- setup: CREATE TABLE unused_cols_demo (id NUMBER, obsolete VARCHAR2(10))
-- setup: ALTER TABLE unused_cols_demo SET UNUSED (obsolete)
-- setup: INSERT INTO unused_cols_demo (id) VALUES (8)
SELECT id FROM unused_cols_demo
-- expect:
8
-- end

-- case: modify_default
-- source: oracle_ddl::modify_default
-- setup: CREATE TABLE mod_default_demo (id NUMBER, label VARCHAR2(20))
-- setup: ALTER TABLE mod_default_demo MODIFY (label DEFAULT 'revised')
-- setup: INSERT INTO mod_default_demo (id) VALUES (1)
SELECT label FROM mod_default_demo
-- expect:
revised
-- end

-- case: add_and_drop_constraint
-- source: oracle_ddl::add_and_drop_constraint
-- setup: CREATE TABLE constraint_demo (id NUMBER, code VARCHAR2(10))
-- setup: ALTER TABLE constraint_demo ADD CONSTRAINT constraint_demo_code_uq UNIQUE (code)
-- setup: INSERT INTO constraint_demo (id, code) VALUES (1, 'same')
INSERT INTO constraint_demo (id, code) VALUES (2, 'same')
-- error: ORA-00001
-- end

-- case: physical_storage_clauses_ignored
-- source: oracle_ddl::physical_storage_clauses_ignored
-- setup: CREATE TABLE physical_demo (id NUMBER, label VARCHAR2(20)) SEGMENT CREATION IMMEDIATE PCTFREE 10 INITRANS 2 STORAGE (INITIAL 64K NEXT 1M) TABLESPACE users LOGGING PARALLEL 4
-- setup: INSERT INTO physical_demo (id, label) VALUES (1, 'stored')
SELECT label FROM physical_demo
-- expect:
stored
-- end

-- case: synonym_is_a_view_over_target
-- source: oracle_ddl::synonym_is_a_view_over_target
-- setup: CREATE SYNONYM people_syn FOR people
SELECT name FROM people_syn WHERE id = 1
-- expect:
Ada
-- end

-- case: create_or_replace_synonym
-- source: oracle_ddl::create_or_replace_synonym
-- setup: CREATE SYNONYM t_syn FOR teams
-- setup: CREATE OR REPLACE SYNONYM t_syn FOR people
SELECT name FROM t_syn WHERE id = 3
-- expect:
Linus
-- end

-- case: drop_synonym
-- source: oracle_ddl::drop_synonym
-- setup: CREATE SYNONYM gone_syn FOR people
-- setup: DROP SYNONYM gone_syn
SELECT COUNT(*) FROM user_tables WHERE table_name = 'GONE_SYN'
-- expect:
0
-- end

-- case: global_temporary_table_delete_rows
-- source: oracle_ddl::global_temporary_table_delete_rows
-- setup: CREATE GLOBAL TEMPORARY TABLE gtt_demo (id NUMBER) ON COMMIT PRESERVE ROWS
-- setup: INSERT INTO gtt_demo (id) VALUES (42)
SELECT id FROM gtt_demo
-- expect:
42
-- end

-- case: comment_on_table_and_column
-- source: oracle_ddl::comment_on_table_and_column
-- setup: COMMENT ON TABLE people IS 'staff directory'
COMMENT ON COLUMN people.name IS 'full display name'
-- ok
-- end

-- case: function_based_index_upper
-- source: oracle_ddl::function_based_index_upper
-- setup: CREATE TABLE ddl_fbi (id NUMBER PRIMARY KEY, name VARCHAR2(50))
-- setup: CREATE INDEX ddl_fbi_uname ON ddl_fbi (UPPER(name))
-- setup: INSERT INTO ddl_fbi (id, name) VALUES (1, 'Ada')
SELECT id FROM ddl_fbi WHERE UPPER(name) = 'ADA'
-- expect:
1
-- end

-- case: function_based_index_expression
-- source: oracle_ddl::function_based_index_expression
-- setup: CREATE TABLE ddl_fbe (id NUMBER PRIMARY KEY, a NUMBER, b NUMBER)
-- setup: CREATE INDEX ddl_fbe_sum ON ddl_fbe (NVL(a, 0) + NVL(b, 0))
-- setup: INSERT INTO ddl_fbe (id, a, b) VALUES (1, 10, NULL)
SELECT id FROM ddl_fbe WHERE NVL(a, 0) + NVL(b, 0) = 10
-- expect:
1
-- end

-- case: unique_function_based_index
-- source: oracle_ddl::unique_function_based_index
-- setup: CREATE TABLE ddl_ufbi (id NUMBER PRIMARY KEY, email VARCHAR2(80))
-- setup: CREATE UNIQUE INDEX ddl_ufbi_email ON ddl_ufbi (LOWER(email))
-- setup: INSERT INTO ddl_ufbi (id, email) VALUES (1, 'A@X.COM')
INSERT INTO ddl_ufbi (id, email) VALUES (2, 'a@x.com')
-- error: ORA-00001
-- end

-- case: range_partition_movement_default
-- source: oracle_ddl::range_partition_movement_default
-- setup: CREATE TABLE part_mv_default (id NUMBER, payload VARCHAR2(20)) PARTITION BY RANGE (id) (PARTITION p1 VALUES LESS THAN (10), PARTITION p2 VALUES LESS THAN (MAXVALUE))
-- setup: INSERT INTO part_mv_default VALUES (1, 'row')
UPDATE part_mv_default SET id = 11 WHERE id = 1
-- error: ORA-14402
-- end

-- case: range_partition_movement_enabled
-- source: oracle_ddl::range_partition_movement_enabled
-- setup: CREATE TABLE part_mv_enabled (id NUMBER, payload VARCHAR2(20)) PARTITION BY RANGE (id) (PARTITION p1 VALUES LESS THAN (10), PARTITION p2 VALUES LESS THAN (MAXVALUE)) ENABLE ROW MOVEMENT
-- setup: INSERT INTO part_mv_enabled VALUES (1, 'row')
UPDATE part_mv_enabled SET id = 11 WHERE id = 1
-- rowcount: 1
-- end

-- case: range_partition_high_values
-- source: oracle_ddl::range_partition_high_values
-- setup: CREATE TABLE part_high (id NUMBER) PARTITION BY RANGE (id) (PARTITION p1 VALUES LESS THAN (10), PARTITION p2 VALUES LESS THAN (MAXVALUE))
SELECT partition_name, partition_position, high_value FROM user_tab_partitions WHERE table_name = 'PART_HIGH' ORDER BY partition_position
-- expect:
P1 | 1 | 10
P2 | 2 | MAXVALUE
-- end

-- case: list_partition_default_route
-- source: oracle_ddl::list_partition_default_route
-- setup: CREATE TABLE part_list (id NUMBER, payload VARCHAR2(20)) PARTITION BY LIST (id) (PARTITION p1 VALUES (1, 2), PARTITION pd VALUES (DEFAULT))
-- setup: INSERT INTO part_list VALUES (1, 'one')
-- setup: INSERT INTO part_list VALUES (3, 'other')
SELECT id, payload FROM part_list ORDER BY id
-- expect:
1 | one
3 | other
-- end

-- case: hash_partition_generated_names_count
-- source: oracle_ddl::hash_partition_generated_names_count
-- setup: CREATE TABLE part_hash (id NUMBER) PARTITION BY HASH (id) PARTITIONS 4
SELECT COUNT(*) FROM user_tab_partitions WHERE table_name = 'PART_HASH'
-- expect:
4
-- end


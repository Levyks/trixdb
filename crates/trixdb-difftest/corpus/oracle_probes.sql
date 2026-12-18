# Oracle Wave 1 probes. Expectations are authored from the pinned Oracle 11g
# Release 2 and Oracle 23ai SQL/PL-SQL references, not observed on a TrixDB
# pass. Reference execution and artifacts are tracked in oracle.json; any
# unavailable reference is recorded as a blocker rather than a pass.

# ---- typed DATE and bind describe -------------------------------------------------

-- case: typed_date_bind_projection
-- bind: date 2024-02-29 13:14:15
SELECT TO_CHAR(:d + 1, 'YYYY-MM-DD HH24:MI:SS') FROM DUAL
-- expect:
2024-03-01 13:14:15
-- end

-- case: typed_date_bind_equality
-- bind: date 2024-02-29 00:00:00
SELECT CASE WHEN :d = DATE '2024-02-29' THEN 'date-eq' ELSE 'date-ne' END FROM DUAL
-- expect:
date-eq
-- end

-- case: typed_date_bind_null_projection
-- bind: null
SELECT NVL(TO_CHAR(:d, 'YYYY-MM-DD'), 'null-date') FROM DUAL
-- expect:
null-date
-- end

-- case: typed_date_bind_to_char_default_format
-- bind: date 2024-02-29 13:14:15
SELECT TO_CHAR(:d) FROM DUAL
-- expect:
2024-02-29 13:14:15
-- end

-- case: date_literal_leap_day_boundary
SELECT TO_CHAR(LAST_DAY(DATE '2024-02-01'), 'YYYY-MM-DD') FROM DUAL
-- expect:
2024-02-29
-- end

-- case: date_literal_invalid_day
SELECT DATE '2024-02-30' FROM DUAL
-- error: ORA-01839
-- end

# ---- headings bound to the original parse -----------------------------------------

-- case: heading_arithmetic_source_text
SELECT 1 + 2 FROM DUAL
-- expect:
3
-- end

-- case: heading_quoted_alias_case
SELECT 1 AS "Mixed Case" FROM DUAL
-- expect:
1
-- end

-- case: heading_named_bind_spelling
-- bind: int 5
SELECT :p + 1 FROM DUAL
-- expect:
6
-- end

-- case: heading_q_quote_literal
SELECT q'[Hello World]' FROM DUAL
-- expect:
Hello World
-- end

-- case: heading_comment_expression
SELECT 1 /* heading probe */ + 2 FROM DUAL
-- expect:
3
-- end

-- case: heading_dbms_lob_substr_spelling
SELECT DBMS_LOB.SUBSTR(TO_CLOB('wxyz'), 2, 1) FROM DUAL
-- expect:
wx
-- end

-- case: heading_keep_dense_rank_spelling
-- setup: CREATE TABLE hk_t (k NUMBER, v NUMBER)
-- setup: INSERT INTO hk_t VALUES (1, 30)
-- setup: INSERT INTO hk_t VALUES (2, 10)
SELECT MIN(v) KEEP (DENSE_RANK FIRST ORDER BY k) FROM hk_t
-- expect:
30
-- end

-- case: heading_parenthesised_union_columns
(SELECT 1 AS x FROM DUAL) UNION (SELECT 2 AS x FROM DUAL) ORDER BY 1
-- expect:
1
2
-- end

-- case: heading_interval_cast_spelling
SELECT CAST('1-6' AS INTERVAL YEAR TO MONTH) FROM DUAL
-- expect:
+01-06
-- end

# ---- intervals --------------------------------------------------------------------

-- case: interval_month_arithmetic_distinguishes_day
SELECT CASE WHEN TO_CHAR(DATE '2024-01-15' + INTERVAL '1' MONTH, 'YYYY-MM-DD') = '2024-02-15' AND TO_CHAR(DATE '2024-01-15' + 1, 'YYYY-MM-DD') = '2024-01-16' THEN 'distinct' ELSE 'same' END FROM DUAL
-- expect:
distinct
-- end

-- case: interval_month_end_boundary_invalid
SELECT DATE '2024-01-31' + INTERVAL '1' MONTH FROM DUAL
-- error: ORA-01839
-- end

-- case: interval_fractional_second_numtodsinterval
SELECT TO_CHAR(TIMESTAMP '2024-01-01 00:00:00' + NUMTODSINTERVAL(0.5, 'SECOND'), 'YYYY-MM-DD HH24:MI:SS.FF') FROM DUAL
-- expect:
2024-01-01 00:00:00.500000
-- end

-- case: interval_negative_year_month
SELECT TO_CHAR(DATE '2024-03-15' + NUMTOYMINTERVAL(-1, 'MONTH'), 'YYYY-MM-DD') FROM DUAL
-- expect:
2024-02-15
-- end

-- case: interval_leading_precision_boundary
SELECT INTERVAL '99' DAY FROM DUAL
-- expect:
+99 00:00:00.000000
-- end

-- case: interval_leading_precision_invalid
SELECT INTERVAL '100' DAY FROM DUAL
-- error: ORA-01873
-- end

-- case: interval_extract_day_field
SELECT EXTRACT(DAY FROM INTERVAL '3 04:05:06' DAY TO SECOND) FROM DUAL
-- expect:
3
-- end

# ---- triggers ---------------------------------------------------------------------

-- case: trigger_statement_level_fires_once_for_multirow
-- setup: CREATE TABLE trg_sl_t (id NUMBER)
-- setup: CREATE TABLE trg_sl_log (what VARCHAR2(20))
-- setup: CREATE OR REPLACE TRIGGER trg_sl_stmt BEFORE INSERT ON trg_sl_t BEGIN INSERT INTO trg_sl_log VALUES ('stmt'); END;
-- setup: INSERT INTO trg_sl_t SELECT 1 FROM DUAL UNION ALL SELECT 2 FROM DUAL
SELECT COUNT(*) FROM trg_sl_log
-- expect:
1
-- end

-- case: trigger_update_of_column_mask_skips_other_column
-- setup: CREATE TABLE trg_mask_t (id NUMBER, v NUMBER)
-- setup: CREATE TABLE trg_mask_log (what VARCHAR2(20))
-- setup: CREATE OR REPLACE TRIGGER trg_mask_tr BEFORE UPDATE OF v ON trg_mask_t FOR EACH ROW BEGIN INSERT INTO trg_mask_log VALUES ('upd'); END;
-- setup: INSERT INTO trg_mask_t VALUES (1, 10)
-- setup: UPDATE trg_mask_t SET id = 2 WHERE id = 1
-- setup: UPDATE trg_mask_t SET v = 20 WHERE id = 2
SELECT COUNT(*) FROM trg_mask_log
-- expect:
1
-- end

-- case: trigger_when_false_skips_row
-- setup: CREATE TABLE trg_when_t (id NUMBER)
-- setup: CREATE TABLE trg_when_log (what VARCHAR2(20))
-- setup: CREATE OR REPLACE TRIGGER trg_when_tr BEFORE INSERT ON trg_when_t FOR EACH ROW WHEN (1 = 0) BEGIN INSERT INTO trg_when_log VALUES ('never'); END;
-- setup: INSERT INTO trg_when_t VALUES (1)
SELECT COUNT(*) FROM trg_when_log
-- expect:
0
-- end

-- case: trigger_created_disabled_does_not_fire
-- setup: CREATE TABLE trg_dis_t (id NUMBER)
-- setup: CREATE TABLE trg_dis_log (what VARCHAR2(20))
-- setup: CREATE OR REPLACE TRIGGER trg_dis_tr BEFORE INSERT ON trg_dis_t FOR EACH ROW DISABLE BEGIN INSERT INTO trg_dis_log VALUES ('fired'); END;
-- setup: INSERT INTO trg_dis_t VALUES (1)
SELECT COUNT(*) FROM trg_dis_log
-- expect:
0
-- end

-- case: trigger_alter_disable_skips_rows
-- setup: CREATE TABLE trg_altr_t (id NUMBER)
-- setup: CREATE TABLE trg_altr_log (what VARCHAR2(20))
-- setup: CREATE OR REPLACE TRIGGER trg_altr_tr BEFORE INSERT ON trg_altr_t FOR EACH ROW BEGIN INSERT INTO trg_altr_log VALUES ('fired'); END;
-- setup: INSERT INTO trg_altr_t VALUES (1)
-- setup: ALTER TRIGGER trg_altr_tr DISABLE
-- setup: INSERT INTO trg_altr_t VALUES (2)
SELECT COUNT(*) FROM trg_altr_log
-- expect:
1
-- end

-- case: trigger_failure_rolls_back_log_row
-- setup: CREATE TABLE trg_rb_t (v NUMBER)
-- setup: CREATE TABLE trg_rb_log (v NUMBER)
-- setup: CREATE OR REPLACE TRIGGER trg_rb_tr AFTER INSERT ON trg_rb_t FOR EACH ROW BEGIN INSERT INTO trg_rb_log VALUES (:NEW.v); RAISE_APPLICATION_ERROR(-20002, 'rollback'); END;
-- setup?: INSERT INTO trg_rb_t VALUES (1)
SELECT COUNT(*) FROM trg_rb_log
-- expect:
0
-- end

-- case: trigger_before_update_old_new_pair
-- setup: CREATE TABLE trg_on_t (id NUMBER, v NUMBER)
-- setup: CREATE TABLE trg_on_log (oldv NUMBER, newv NUMBER)
-- setup: CREATE OR REPLACE TRIGGER trg_on_tr BEFORE UPDATE ON trg_on_t FOR EACH ROW BEGIN INSERT INTO trg_on_log VALUES (:OLD.v, :NEW.v); END;
-- setup: INSERT INTO trg_on_t VALUES (1, 10)
-- setup: UPDATE trg_on_t SET v = 20 WHERE id = 1
SELECT oldv, newv FROM trg_on_log
-- expect:
10 | 20
-- end

-- case: trigger_instead_of_insert_on_view_redirects
-- setup: CREATE TABLE trg_iov_t (id NUMBER, name VARCHAR2(50))
-- setup: CREATE VIEW trg_iov_v AS SELECT id, name FROM trg_iov_t
-- setup: CREATE OR REPLACE TRIGGER trg_iov_tr INSTEAD OF INSERT ON trg_iov_v FOR EACH ROW BEGIN INSERT INTO trg_iov_t (id, name) VALUES (:NEW.id, UPPER(:NEW.name)); END;
-- setup: INSERT INTO trg_iov_v (id, name) VALUES (1, 'ada')
SELECT name FROM trg_iov_t WHERE id = 1
-- expect:
ADA
-- end

-- case: trigger_statement_trigger_reads_table_allowed
-- setup: CREATE TABLE trg_sr_t (id NUMBER)
-- setup: CREATE TABLE trg_sr_log (n NUMBER)
-- setup: INSERT INTO trg_sr_t VALUES (1)
-- setup: CREATE OR REPLACE TRIGGER trg_sr_tr BEFORE INSERT ON trg_sr_t BEGIN INSERT INTO trg_sr_log SELECT COUNT(*) FROM trg_sr_t; END;
INSERT INTO trg_sr_t VALUES (2)
-- rowcount: 1
-- verify: SELECT n FROM trg_sr_log => 1
-- end

-- case: trigger_compound_insert_probe
-- setup: CREATE TABLE trg_cmp_t (id NUMBER)
-- setup: CREATE TABLE trg_cmp_log (id NUMBER)
-- setup: CREATE OR REPLACE TRIGGER trg_cmp_tr FOR INSERT ON trg_cmp_t COMPOUND TRIGGER AFTER EACH ROW IS BEGIN INSERT INTO trg_cmp_log VALUES (:NEW.id); END AFTER EACH ROW; END;
-- setup: INSERT INTO trg_cmp_t VALUES (1)
SELECT COUNT(*) FROM trg_cmp_log
-- expect:
1
-- end

# ---- missing/untested vendor features ---------------------------------------------

-- case: json_object_constructor
SELECT JSON_OBJECT('a' VALUE 1) FROM DUAL
-- expect:
{"a":1}
-- end

-- case: json_array_constructor
SELECT JSON_ARRAY(1, 2) FROM DUAL
-- expect:
[1,2]
-- end

-- case: json_table_basic
SELECT x FROM JSON_TABLE('{"a":1}', '$' COLUMNS (x NUMBER PATH '$.a')) jt
-- expect:
1
-- end

-- case: json_value_default_expression
SELECT JSON_VALUE('{}', '$.a' DEFAULT (1 + 2) ON EMPTY) FROM DUAL
-- error: ORA-40455
-- end

-- case: nls_numeric_characters_affects_to_char
-- setup: ALTER SESSION SET NLS_NUMERIC_CHARACTERS = ',.'
SELECT TO_CHAR(1234.5) FROM DUAL
-- expect:
1.234,5
-- end

-- case: deferrable_constraint_metadata
-- setup: CREATE TABLE defer_t (id NUMBER CONSTRAINT defer_pk PRIMARY KEY DEFERRABLE INITIALLY DEFERRED)
SELECT deferrable, deferred FROM user_constraints WHERE constraint_name = 'DEFER_PK'
-- expect:
DEFERRABLE | DEFERRED
-- end

-- case: invisible_column_omitted_from_wildcard
-- setup: CREATE TABLE inv_t (a NUMBER, b NUMBER INVISIBLE)
-- setup: INSERT INTO inv_t (a, b) VALUES (1, 2)
SELECT * FROM inv_t
-- expect:
1
-- end

-- case: forall_bulk_insert_probe
-- setup: CREATE TABLE forall_t (v NUMBER)
DECLARE
  TYPE numtab IS TABLE OF NUMBER;
  l numtab := numtab(1, 2, 3);
BEGIN
  FORALL i IN 1..l.COUNT
    INSERT INTO forall_t VALUES (l(i));
END;
-- ok
-- verify: SELECT COUNT(*) FROM forall_t => 3
-- end

-- case: bulk_collect_probe
-- setup: CREATE TABLE bc_t (v NUMBER)
-- setup: CREATE TABLE bc_out (n NUMBER)
-- setup: INSERT INTO bc_t VALUES (10)
-- setup: INSERT INTO bc_t VALUES (20)
DECLARE
  TYPE numtab IS TABLE OF NUMBER;
  l numtab;
BEGIN
  SELECT v BULK COLLECT INTO l FROM bc_t;
  INSERT INTO bc_out VALUES (l.COUNT);
END;
-- ok
-- verify: SELECT n FROM bc_out => 2
-- end

-- case: package_variable_probe
-- setup: CREATE OR REPLACE PACKAGE pkg_state AS g NUMBER := 7; FUNCTION get_value RETURN NUMBER; END;
-- setup: CREATE OR REPLACE PACKAGE BODY pkg_state AS FUNCTION get_value RETURN NUMBER IS BEGIN RETURN g; END; END;
SELECT pkg_state.get_value() FROM DUAL
-- expect:
7
-- end

-- case: xmltable_probe
SELECT x FROM XMLTABLE('/a' PASSING XMLTYPE('<a>7</a>') COLUMNS x NUMBER PATH '.') xt
-- expect:
7
-- end

-- case: object_type_catalog_probe
-- setup: CREATE OR REPLACE TYPE probe_obj AS OBJECT (x NUMBER)
SELECT COUNT(*) FROM user_types WHERE type_name = 'PROBE_OBJ'
-- expect:
1
-- end

-- case: collection_type_catalog_probe
-- setup: CREATE OR REPLACE TYPE probe_tab AS TABLE OF NUMBER
SELECT COUNT(*) FROM user_types WHERE type_name = 'PROBE_TAB'
-- expect:
1
-- end

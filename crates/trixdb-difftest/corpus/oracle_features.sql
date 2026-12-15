# Oracle-lane feature probes, judged by the real server (23ai), not by TrixDB.

-- case: json_value_scalar_path
SELECT JSON_VALUE('{"a":{"b":42}}', '$.a.b') FROM DUAL
-- expect:
42
-- end

-- case: json_value_returning_number
SELECT JSON_VALUE('{"a":"12"}', '$.a' RETURNING NUMBER) + 1 FROM DUAL
-- expect:
13
-- end

-- case: json_value_default_on_empty
SELECT JSON_VALUE('{"a":1}', '$.b' DEFAULT 'none' ON EMPTY) FROM DUAL
-- expect:
none
-- end

-- case: json_value_default_on_error
SELECT JSON_VALUE('{"a":[1,2]}', '$.a' DEFAULT 'bad' ON ERROR) FROM DUAL
-- expect:
bad
-- end

-- case: json_value_error_on_error
SELECT JSON_VALUE('{"a":[1,2]}', '$.a' ERROR ON ERROR) FROM DUAL
-- error: ORA-40456

-- case: json_value_multiple_values_error
SELECT JSON_VALUE('{"a":[1,2]}', '$.a[*]' ERROR ON ERROR) FROM DUAL
-- error: ORA-40470
-- end

-- case: json_value_error_on_empty
SELECT JSON_VALUE('{"a":1}', '$.b' ERROR ON EMPTY) FROM DUAL
-- error: ORA-40462
-- end

-- case: json_value_null_on_empty_default
SELECT NVL(JSON_VALUE('{"a":1}', '$.b'), 'null') FROM DUAL
-- expect:
null
-- end

-- case: json_value_array_element
SELECT JSON_VALUE('{"a":[10,20,30]}', '$.a[1]') FROM DUAL
-- expect:
20
-- end

-- case: json_query_object
SELECT JSON_QUERY('{"a":{"b":1}}', '$.a') FROM DUAL
-- expect:
{"b":1}
-- end

-- case: json_query_array
SELECT JSON_QUERY('{"a":[1,2]}', '$.a') FROM DUAL
-- expect:
[1,2]
-- end

-- case: json_query_with_wrapper
SELECT JSON_QUERY('{"a":1}', '$.a' WITH WRAPPER) FROM DUAL
-- expect:
[1]
-- end

-- case: json_query_with_conditional_wrapper_on_array
SELECT JSON_QUERY('{"a":[1,2]}', '$.a' WITH CONDITIONAL ARRAY WRAPPER) FROM DUAL
-- expect:
[1,2]
-- end

-- case: json_query_with_conditional_wrapper_on_scalar
SELECT JSON_QUERY('{"a":5}', '$.a' WITH CONDITIONAL ARRAY WRAPPER) FROM DUAL
-- expect:
5
-- end

-- case: json_query_scalar_without_wrapper
SELECT NVL(JSON_QUERY('{"a":5}', '$.a'), 'null') FROM DUAL
-- expect:
5
-- end

-- case: json_query_error_on_error
SELECT JSON_QUERY('{"a":[1,2]}', '$.a[*]' ERROR ON ERROR) FROM DUAL
-- error: ORA-40480
-- end

-- case: json_query_empty_array_on_empty
SELECT JSON_QUERY('{"a":5}', '$.b' EMPTY ARRAY ON EMPTY) FROM DUAL
-- expect:
[]
-- end

-- case: json_query_wildcard_with_wrapper
SELECT JSON_QUERY('{"a":[{"b":1},{"b":2}]}', '$.a[*].b' WITH WRAPPER) FROM DUAL
-- expect:
[1,2]
-- end

-- case: json_exists_present
SELECT 1 FROM DUAL WHERE JSON_EXISTS('{"a":1}', '$.a')
-- expect:
1
-- end

-- case: json_exists_absent
SELECT COUNT(*) FROM DUAL WHERE JSON_EXISTS('{"a":1}', '$.b')
-- expect:
0
-- end

-- case: json_exists_filter
SELECT COUNT(*) FROM DUAL WHERE JSON_EXISTS('{"a":[{"b":1},{"b":5}]}', '$.a[*]?(@.b > 3)')
-- expect:
1
-- end

-- case: json_exists_filter_no_match
SELECT COUNT(*) FROM DUAL WHERE JSON_EXISTS('{"a":[{"b":1},{"b":2}]}', '$.a[*]?(@.b > 3)')
-- expect:
0
-- end

-- case: json_exists_error_on_error
SELECT COUNT(*) FROM DUAL WHERE JSON_EXISTS('not json', '$.a' ERROR ON ERROR)
-- error: ORA-40441
-- end

-- case: json_exists_true_on_error
SELECT COUNT(*) FROM DUAL WHERE JSON_EXISTS('not json', '$.a' TRUE ON ERROR)
-- expect:
1
-- end

-- case: json_value_from_column
-- setup: CREATE TABLE jv_t (id NUMBER, doc VARCHAR2(200))
-- setup: INSERT INTO jv_t VALUES (1, '{"name":"ada","age":36}')
-- setup: INSERT INTO jv_t VALUES (2, '{"name":"alan"}')
SELECT id, JSON_VALUE(doc, '$.name'), JSON_VALUE(doc, '$.age' RETURNING NUMBER DEFAULT 0 ON EMPTY) FROM jv_t ORDER BY id
-- expect:
1 | ada | 36
2 | alan | 0
-- end

# ---- lock waits --------------------------------------------------------

-- case: lock_nowait_conflict
-- setup: CREATE TABLE lw_t (id NUMBER PRIMARY KEY, v NUMBER)
-- setup: INSERT INTO lw_t VALUES (1, 10)
-- setup: INSERT INTO lw_t VALUES (2, 20)
-- setup: COMMIT
-- hold: UPDATE lw_t SET v = 11 WHERE id = 1
SELECT v FROM lw_t WHERE id = 1 FOR UPDATE NOWAIT
-- error: ORA-00054
-- end

-- case: lock_nowait_other_row_is_free
-- setup: CREATE TABLE lw_t2 (id NUMBER PRIMARY KEY, v NUMBER)
-- setup: INSERT INTO lw_t2 VALUES (1, 10)
-- setup: INSERT INTO lw_t2 VALUES (2, 20)
-- setup: COMMIT
-- hold: UPDATE lw_t2 SET v = 11 WHERE id = 1
SELECT v FROM lw_t2 WHERE id = 2 FOR UPDATE NOWAIT
-- expect:
20
-- end

-- case: lock_wait_timeout
-- setup: CREATE TABLE lw_t3 (id NUMBER PRIMARY KEY, v NUMBER)
-- setup: INSERT INTO lw_t3 VALUES (1, 10)
-- setup: COMMIT
-- hold: UPDATE lw_t3 SET v = 11 WHERE id = 1
SELECT v FROM lw_t3 WHERE id = 1 FOR UPDATE WAIT 1
-- error: ORA-00054
-- end

-- case: lock_skip_locked
-- setup: CREATE TABLE lw_t4 (id NUMBER PRIMARY KEY, v NUMBER)
-- setup: INSERT INTO lw_t4 VALUES (1, 10)
-- setup: INSERT INTO lw_t4 VALUES (2, 20)
-- setup: INSERT INTO lw_t4 VALUES (3, 30)
-- setup: COMMIT
-- hold: UPDATE lw_t4 SET v = 11 WHERE id = 2
SELECT id FROM lw_t4 ORDER BY id FOR UPDATE SKIP LOCKED
-- expect:
1
3
-- end

-- case: lock_table_nowait_conflict
-- setup: CREATE TABLE lw_t5 (id NUMBER PRIMARY KEY, v NUMBER)
-- setup: INSERT INTO lw_t5 VALUES (1, 10)
-- setup: COMMIT
-- hold: UPDATE lw_t5 SET v = 11 WHERE id = 1
LOCK TABLE lw_t5 IN EXCLUSIVE MODE NOWAIT
-- error: ORA-00054
-- end

-- case: lock_table_free
-- setup: CREATE TABLE lw_t6 (id NUMBER)
LOCK TABLE lw_t6 IN EXCLUSIVE MODE NOWAIT
-- ok
-- end

# ---- constraint states -------------------------------------------------

-- case: constraint_disable_allows_violation
-- setup: CREATE TABLE ce_t (id NUMBER CONSTRAINT ce_pk PRIMARY KEY, v NUMBER CONSTRAINT ce_ck CHECK (v > 0))
-- setup: ALTER TABLE ce_t DISABLE CONSTRAINT ce_ck
-- setup: INSERT INTO ce_t VALUES (1, -5)
SELECT v FROM ce_t WHERE id = 1
-- expect:
-5
-- end

-- case: constraint_enable_validate_rejects_existing_violation
-- setup: CREATE TABLE ce_t2 (id NUMBER, v NUMBER CONSTRAINT ce_ck2 CHECK (v > 0))
-- setup: ALTER TABLE ce_t2 DISABLE CONSTRAINT ce_ck2
-- setup: INSERT INTO ce_t2 VALUES (1, -5)
ALTER TABLE ce_t2 ENABLE CONSTRAINT ce_ck2
-- error: ORA-02293
-- end

-- case: constraint_enable_novalidate_checks_new_rows
-- setup: CREATE TABLE ce_t3 (id NUMBER, v NUMBER CONSTRAINT ce_ck3 CHECK (v > 0))
-- setup: ALTER TABLE ce_t3 DISABLE CONSTRAINT ce_ck3
-- setup: INSERT INTO ce_t3 VALUES (1, -5)
-- setup: ALTER TABLE ce_t3 ENABLE NOVALIDATE CONSTRAINT ce_ck3
INSERT INTO ce_t3 VALUES (2, -7)
-- error: ORA-02290
-- end

-- case: constraint_enable_novalidate_keeps_old_rows
-- setup: CREATE TABLE ce_t4 (id NUMBER, v NUMBER CONSTRAINT ce_ck4 CHECK (v > 0))
-- setup: ALTER TABLE ce_t4 DISABLE CONSTRAINT ce_ck4
-- setup: INSERT INTO ce_t4 VALUES (1, -5)
-- setup: ALTER TABLE ce_t4 ENABLE NOVALIDATE CONSTRAINT ce_ck4
SELECT COUNT(*) FROM ce_t4
-- expect:
1
-- end

-- case: constraint_status_in_dictionary
-- setup: CREATE TABLE ce_t5 (id NUMBER CONSTRAINT ce_pk5 PRIMARY KEY, v NUMBER CONSTRAINT ce_ck5 CHECK (v > 0))
-- setup: ALTER TABLE ce_t5 DISABLE CONSTRAINT ce_ck5
SELECT constraint_name, constraint_type, status, validated FROM user_constraints WHERE table_name = 'CE_T5' ORDER BY constraint_name
-- expect:
CE_CK5 | C | DISABLED | NOT VALIDATED
CE_PK5 | P | ENABLED | VALIDATED
-- end

-- case: constraint_novalidate_status_in_dictionary
-- setup: CREATE TABLE ce_t6 (id NUMBER, v NUMBER CONSTRAINT ce_ck6 CHECK (v > 0))
-- setup: ALTER TABLE ce_t6 DISABLE CONSTRAINT ce_ck6
-- setup: ALTER TABLE ce_t6 ENABLE NOVALIDATE CONSTRAINT ce_ck6
SELECT status, validated FROM user_constraints WHERE constraint_name = 'CE_CK6'
-- expect:
ENABLED | NOT VALIDATED
-- end

-- case: constraint_created_disabled
-- setup: CREATE TABLE ce_t7 (id NUMBER, v NUMBER CONSTRAINT ce_ck7 CHECK (v > 0) DISABLE)
-- setup: INSERT INTO ce_t7 VALUES (1, -1)
SELECT status FROM all_constraints WHERE constraint_name = 'CE_CK7'
-- expect:
DISABLED
-- end

-- case: constraint_disable_primary_key_allows_duplicates
-- setup: CREATE TABLE ce_t8 (id NUMBER CONSTRAINT ce_pk8 PRIMARY KEY)
-- setup: ALTER TABLE ce_t8 DISABLE CONSTRAINT ce_pk8
-- setup: INSERT INTO ce_t8 VALUES (1)
-- setup: INSERT INTO ce_t8 VALUES (1)
SELECT COUNT(*) FROM ce_t8
-- expect:
2
-- end

-- case: constraint_enable_primary_key_rejects_duplicates
-- setup: CREATE TABLE ce_t9 (id NUMBER CONSTRAINT ce_pk9 PRIMARY KEY)
-- setup: ALTER TABLE ce_t9 DISABLE CONSTRAINT ce_pk9
-- setup: INSERT INTO ce_t9 VALUES (1)
-- setup: INSERT INTO ce_t9 VALUES (1)
ALTER TABLE ce_t9 ENABLE CONSTRAINT ce_pk9
-- error: ORA-02437
-- end

-- case: constraint_disable_foreign_key_allows_orphans
-- setup: CREATE TABLE ce_p (id NUMBER PRIMARY KEY)
-- setup: CREATE TABLE ce_c (id NUMBER, pid NUMBER CONSTRAINT ce_fk REFERENCES ce_p (id))
-- setup: ALTER TABLE ce_c DISABLE CONSTRAINT ce_fk
-- setup: INSERT INTO ce_c VALUES (1, 99)
SELECT COUNT(*) FROM ce_c
-- expect:
1
-- end

-- case: constraint_enable_foreign_key_rejects_orphans
-- setup: CREATE TABLE ce_p2 (id NUMBER PRIMARY KEY)
-- setup: CREATE TABLE ce_c2 (id NUMBER, pid NUMBER CONSTRAINT ce_fk2 REFERENCES ce_p2 (id))
-- setup: ALTER TABLE ce_c2 DISABLE CONSTRAINT ce_fk2
-- setup: INSERT INTO ce_c2 VALUES (1, 99)
ALTER TABLE ce_c2 ENABLE CONSTRAINT ce_fk2
-- error: ORA-02298
-- end

-- case: constraint_drop_by_name
-- setup: CREATE TABLE ce_t10 (id NUMBER, v NUMBER CONSTRAINT ce_ck10 CHECK (v > 0))
-- setup: ALTER TABLE ce_t10 DROP CONSTRAINT ce_ck10
-- setup: INSERT INTO ce_t10 VALUES (1, -1)
SELECT COUNT(*) FROM ce_t10
-- expect:
1
-- end

# ---- ROWID in joins, views and DML -------------------------------------

-- case: rowid_self_join
-- setup: CREATE TABLE rw_a (id NUMBER, name VARCHAR2(10))
-- setup: INSERT INTO rw_a VALUES (1, 'a')
-- setup: INSERT INTO rw_a VALUES (2, 'b')
-- setup: INSERT INTO rw_a VALUES (3, 'c')
SELECT COUNT(*) FROM rw_a x, rw_a y WHERE x.rowid = y.rowid
-- expect:
3
-- end

-- case: rowid_join_through_view
-- setup: CREATE TABLE rw_a2 (id NUMBER, name VARCHAR2(10))
-- setup: INSERT INTO rw_a2 VALUES (1, 'a')
-- setup: INSERT INTO rw_a2 VALUES (2, 'b')
-- setup: CREATE VIEW rw_v2 AS SELECT a.id, a.rowid AS rid FROM rw_a2 a
SELECT a.name FROM rw_v2 v JOIN rw_a2 a ON a.rowid = v.rid WHERE v.id = 2
-- expect:
b
-- end

-- case: rowid_delete_by_subquery
-- setup: CREATE TABLE rw_a3 (id NUMBER, name VARCHAR2(10))
-- setup: INSERT INTO rw_a3 VALUES (1, 'a')
-- setup: INSERT INTO rw_a3 VALUES (1, 'a')
-- setup: INSERT INTO rw_a3 VALUES (2, 'b')
DELETE FROM rw_a3 WHERE rowid NOT IN (SELECT MIN(rowid) FROM rw_a3 GROUP BY id)
-- rowcount: 1
-- end

-- case: rowid_update_by_value
-- setup: CREATE TABLE rw_a4 (id NUMBER, name VARCHAR2(10))
-- setup: INSERT INTO rw_a4 VALUES (1, 'a')
-- setup: INSERT INTO rw_a4 VALUES (2, 'b')
UPDATE rw_a4 SET name = 'z' WHERE rowid = (SELECT rowid FROM rw_a4 WHERE id = 2)
-- rowcount: 1
-- end

-- case: rowid_text_length
-- setup: CREATE TABLE rw_a5 (id NUMBER)
-- setup: INSERT INTO rw_a5 VALUES (1)
SELECT LENGTH(ROWIDTOCHAR(rowid)) FROM rw_a5
-- expect:
18
-- end

-- case: rowid_roundtrip_through_char
-- setup: CREATE TABLE rw_a6 (id NUMBER)
-- setup: INSERT INTO rw_a6 VALUES (1)
-- setup: INSERT INTO rw_a6 VALUES (2)
SELECT id FROM rw_a6 WHERE rowid = CHARTOROWID((SELECT ROWIDTOCHAR(rowid) FROM rw_a6 WHERE id = 2))
-- expect:
2
-- end

-- case: rowid_in_group_by_subquery_join
-- setup: CREATE TABLE rw_a7 (id NUMBER, grp NUMBER)
-- setup: INSERT INTO rw_a7 VALUES (1, 1)
-- setup: INSERT INTO rw_a7 VALUES (2, 1)
-- setup: INSERT INTO rw_a7 VALUES (3, 2)
SELECT COUNT(*) FROM rw_a7 t JOIN (SELECT MIN(rowid) AS r FROM rw_a7 GROUP BY grp) m ON t.rowid = m.r
-- expect:
2
-- end

-- case: rowid_distinct_per_row
-- setup: CREATE TABLE rw_a8 (id NUMBER)
-- setup: INSERT INTO rw_a8 VALUES (1)
-- setup: INSERT INTO rw_a8 VALUES (1)
SELECT COUNT(DISTINCT rowid) FROM rw_a8
-- expect:
2
-- end

# ---- stored functions inside DML ---------------------------------------

-- case: stored_function_in_insert_values
-- setup: CREATE TABLE sf_t (id NUMBER, v NUMBER)
-- setup: CREATE OR REPLACE FUNCTION sf_dbl (n NUMBER) RETURN NUMBER IS BEGIN RETURN n * 2; END;
-- setup: INSERT INTO sf_t VALUES (1, sf_dbl(5))
SELECT v FROM sf_t
-- expect:
10
-- end

-- case: stored_function_in_update_set_and_where
-- setup: CREATE TABLE sf_t2 (id NUMBER, v NUMBER)
-- setup: CREATE OR REPLACE FUNCTION sf_dbl2 (n NUMBER) RETURN NUMBER IS BEGIN RETURN n * 2; END;
-- setup: INSERT INTO sf_t2 VALUES (1, 3)
-- setup: INSERT INTO sf_t2 VALUES (2, 8)
-- setup: UPDATE sf_t2 SET v = sf_dbl2(v) WHERE sf_dbl2(id) = 2
SELECT id, v FROM sf_t2 ORDER BY id
-- expect:
1 | 6
2 | 8
-- end

-- case: stored_function_in_delete_where
-- setup: CREATE TABLE sf_t3 (id NUMBER)
-- setup: CREATE OR REPLACE FUNCTION sf_dbl3 (n NUMBER) RETURN NUMBER IS BEGIN RETURN n * 2; END;
-- setup: INSERT INTO sf_t3 VALUES (1)
-- setup: INSERT INTO sf_t3 VALUES (2)
DELETE FROM sf_t3 WHERE sf_dbl3(id) = 4
-- rowcount: 1
-- end

-- case: stored_function_in_insert_select
-- setup: CREATE TABLE sf_t4 (id NUMBER)
-- setup: CREATE TABLE sf_t4b (id NUMBER)
-- setup: CREATE OR REPLACE FUNCTION sf_dbl4 (n NUMBER) RETURN NUMBER IS BEGIN RETURN n * 2; END;
-- setup: INSERT INTO sf_t4 VALUES (1)
-- setup: INSERT INTO sf_t4 VALUES (2)
-- setup: INSERT INTO sf_t4b SELECT sf_dbl4(id) FROM sf_t4
SELECT id FROM sf_t4b ORDER BY id
-- expect:
2
4
-- end

-- case: stored_function_in_merge
-- setup: CREATE TABLE sf_t5 (id NUMBER, v NUMBER)
-- setup: CREATE OR REPLACE FUNCTION sf_dbl5 (n NUMBER) RETURN NUMBER IS BEGIN RETURN n * 2; END;
-- setup: INSERT INTO sf_t5 VALUES (1, 1)
-- setup: MERGE INTO sf_t5 t USING (SELECT 1 AS id FROM DUAL) s ON (t.id = s.id) WHEN MATCHED THEN UPDATE SET v = sf_dbl5(10)
SELECT v FROM sf_t5
-- expect:
20
-- end

-- case: stored_function_with_dml_in_dml_is_rejected
-- setup: CREATE TABLE sf_t6 (id NUMBER)
-- setup: CREATE OR REPLACE FUNCTION sf_ins (n NUMBER) RETURN NUMBER IS BEGIN INSERT INTO sf_t6 VALUES (n); RETURN n; END;
SELECT sf_ins(1) FROM DUAL
-- error: ORA-14551
-- end

# ---- trigger gaps --------------------------------------------------------

-- case: trigger_mutating_table_is_ora_04091
-- setup: CREATE TABLE tg_m (id NUMBER, n NUMBER)
-- setup: CREATE OR REPLACE TRIGGER tg_m_bu BEFORE UPDATE ON tg_m FOR EACH ROW DECLARE c NUMBER; BEGIN SELECT COUNT(*) INTO c FROM tg_m; :NEW.n := c; END;
-- setup: INSERT INTO tg_m (id) VALUES (1)
UPDATE tg_m SET id = 2
-- error: ORA-04091
-- end

-- case: trigger_fires_for_merge_insert_and_update
-- setup: CREATE TABLE tg_t (id NUMBER, v NUMBER)
-- setup: CREATE TABLE tg_log (what VARCHAR2(10))
-- setup: CREATE OR REPLACE TRIGGER tg_t_ai AFTER INSERT ON tg_t FOR EACH ROW BEGIN INSERT INTO tg_log VALUES ('ins'); END;
-- setup: CREATE OR REPLACE TRIGGER tg_t_au AFTER UPDATE ON tg_t FOR EACH ROW BEGIN INSERT INTO tg_log VALUES ('upd'); END;
-- setup: INSERT INTO tg_t VALUES (1, 1)
-- setup: MERGE INTO tg_t t USING (SELECT 1 AS id, 5 AS v FROM DUAL UNION ALL SELECT 2, 6 FROM DUAL) s ON (t.id = s.id) WHEN MATCHED THEN UPDATE SET v = s.v WHEN NOT MATCHED THEN INSERT (id, v) VALUES (s.id, s.v)
SELECT what, COUNT(*) FROM tg_log GROUP BY what ORDER BY what
-- expect:
ins | 2
upd | 1
-- end

-- case: trigger_fires_for_insert_all
-- setup: CREATE TABLE tg_t2 (id NUMBER)
-- setup: CREATE TABLE tg_log2 (what VARCHAR2(10))
-- setup: CREATE OR REPLACE TRIGGER tg_t2_ai AFTER INSERT ON tg_t2 FOR EACH ROW BEGIN INSERT INTO tg_log2 VALUES ('ins'); END;
-- setup: INSERT ALL INTO tg_t2 VALUES (1) INTO tg_t2 VALUES (2) SELECT * FROM DUAL
SELECT COUNT(*) FROM tg_log2
-- expect:
2
-- end

-- case: trigger_fires_for_cascaded_delete
-- setup: CREATE TABLE tg_p (id NUMBER PRIMARY KEY)
-- setup: CREATE TABLE tg_c (id NUMBER, pid NUMBER REFERENCES tg_p (id) ON DELETE CASCADE)
-- setup: CREATE TABLE tg_log3 (what VARCHAR2(10))
-- setup: CREATE OR REPLACE TRIGGER tg_c_ad AFTER DELETE ON tg_c FOR EACH ROW BEGIN INSERT INTO tg_log3 VALUES ('del'); END;
-- setup: INSERT INTO tg_p VALUES (1)
-- setup: INSERT INTO tg_c VALUES (10, 1)
-- setup: INSERT INTO tg_c VALUES (11, 1)
-- setup: DELETE FROM tg_p WHERE id = 1
SELECT COUNT(*) FROM tg_log3
-- expect:
2
-- end

-- case: instead_of_update_trigger_on_view
-- setup: CREATE TABLE tg_base (id NUMBER, v NUMBER)
-- setup: INSERT INTO tg_base VALUES (1, 1)
-- setup: CREATE VIEW tg_view AS SELECT id, v FROM tg_base
-- setup: CREATE OR REPLACE TRIGGER tg_view_iu INSTEAD OF UPDATE ON tg_view FOR EACH ROW BEGIN UPDATE tg_base SET v = :NEW.v * 10 WHERE id = :OLD.id; END;
-- setup: UPDATE tg_view SET v = 4 WHERE id = 1
SELECT v FROM tg_base
-- expect:
40
-- end

-- case: instead_of_delete_trigger_on_view
-- setup: CREATE TABLE tg_base2 (id NUMBER, v NUMBER)
-- setup: INSERT INTO tg_base2 VALUES (1, 1)
-- setup: INSERT INTO tg_base2 VALUES (2, 2)
-- setup: CREATE VIEW tg_view2 AS SELECT id, v FROM tg_base2
-- setup: CREATE OR REPLACE TRIGGER tg_view2_id INSTEAD OF DELETE ON tg_view2 FOR EACH ROW BEGIN UPDATE tg_base2 SET v = -1 WHERE id = :OLD.id; END;
-- setup: DELETE FROM tg_view2 WHERE id = 2
SELECT id, v FROM tg_base2 ORDER BY id
-- expect:
1 | 1
2 | -1
-- end

-- case: trigger_dbms_output_does_not_fail_dml
-- setup: CREATE TABLE tg_t3 (id NUMBER)
-- setup: CREATE OR REPLACE TRIGGER tg_t3_ai AFTER INSERT ON tg_t3 FOR EACH ROW BEGIN DBMS_OUTPUT.PUT_LINE('row ' || :NEW.id); END;
INSERT INTO tg_t3 VALUES (1)
-- rowcount: 1
-- end

-- case: trigger_before_row_modifies_new_in_merge
-- setup: CREATE TABLE tg_t4 (id NUMBER, v NUMBER)
-- setup: CREATE OR REPLACE TRIGGER tg_t4_bi BEFORE INSERT ON tg_t4 FOR EACH ROW BEGIN :NEW.v := :NEW.v + 100; END;
-- setup: MERGE INTO tg_t4 t USING (SELECT 1 AS id, 5 AS v FROM DUAL) s ON (t.id = s.id) WHEN NOT MATCHED THEN INSERT (id, v) VALUES (s.id, s.v)
SELECT v FROM tg_t4
-- expect:
105
-- end

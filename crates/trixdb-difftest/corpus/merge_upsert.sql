# Ported from dbsaci tests/corpus/merge_upsert.sql by review/oracle/tools/port_corpus.py.

-- fixture: CREATE TABLE mtgt (id NUMBER(10) PRIMARY KEY, val VARCHAR2(50))
-- fixture: CREATE TABLE msrc (id NUMBER(10) PRIMARY KEY, val VARCHAR2(50))
-- fixture: CREATE TABLE rv_mt (id NUMBER(10), v VARCHAR2(10))

-- case: merge_update_reports_rowcount
-- source: merge_upsert::merge_update_reports_rowcount
-- setup: TRUNCATE TABLE mtgt
-- setup: INSERT INTO mtgt (id, val) VALUES (1, 'old')
MERGE INTO mtgt d USING (SELECT 1 AS id, 'new' AS val FROM DUAL) s ON (d.id = s.id)
WHEN MATCHED THEN UPDATE SET d.val = s.val
-- rowcount: 1
-- end

-- case: merge_updates_the_row
-- source: merge_upsert::merge_updates_the_row
-- setup: TRUNCATE TABLE mtgt
-- setup: INSERT INTO mtgt (id, val) VALUES (1, 'old')
-- setup: MERGE INTO mtgt d USING (SELECT 1 AS id, 'new' AS val FROM DUAL) s ON (d.id = s.id) WHEN MATCHED THEN UPDATE SET d.val = s.val
SELECT val FROM mtgt WHERE id = 1
-- expect:
new
-- end

-- case: merge_inserts_when_not_matched
-- source: merge_upsert::merge_inserts_when_not_matched
-- setup: TRUNCATE TABLE mtgt
-- setup: MERGE INTO mtgt d USING (SELECT 2 AS id, 'fresh' AS val FROM DUAL) s ON (d.id = s.id) WHEN NOT MATCHED THEN INSERT (id, val) VALUES (s.id, s.val)
SELECT val FROM mtgt WHERE id = 2
-- expect:
fresh
-- end

-- case: merge_both_branches
-- source: merge_upsert::merge_both_branches
-- setup: TRUNCATE TABLE mtgt
-- setup: INSERT INTO mtgt (id, val) VALUES (1, 'old')
-- setup: CREATE TABLE msrc2 (id NUMBER(10), val VARCHAR2(50))
-- setup: TRUNCATE TABLE msrc2
-- setup: INSERT INTO msrc2 VALUES (1, 'upd')
-- setup: INSERT INTO msrc2 VALUES (3, 'ins')
-- setup: MERGE INTO mtgt d USING msrc2 s ON (d.id = s.id) WHEN MATCHED THEN UPDATE SET d.val = s.val WHEN NOT MATCHED THEN INSERT (id, val) VALUES (s.id, s.val)
SELECT id, val FROM mtgt ORDER BY id
-- expect:
1 | upd
3 | ins
-- end

-- case: merge_matched_delete_clause
-- source: merge_upsert::merge_matched_delete_clause
-- setup: TRUNCATE TABLE mtgt
-- setup: INSERT INTO mtgt (id, val) VALUES (1, 'keep')
-- setup: INSERT INTO mtgt (id, val) VALUES (2, 'drop')
-- setup: MERGE INTO mtgt d USING (SELECT 2 AS id FROM DUAL) s ON (d.id = s.id) WHEN MATCHED THEN UPDATE SET d.val = 'updated' DELETE WHERE d.val = 'updated'
SELECT id FROM mtgt ORDER BY id
-- expect:
1
-- end

# MERGE semantics from the 0.3.0 translator review (no unique key on the
# target, UPDATE/INSERT WHERE filters, DELETE WHERE after UPDATE).

-- case: merge_without_unique_key_honours_on
-- source: merge_upsert::merge_without_unique_key_honours_on
-- setup: DELETE FROM rv_mt
-- setup: INSERT INTO rv_mt (id, v) VALUES (1, 'a')
-- setup: MERGE INTO rv_mt d USING (SELECT 1 id, 'b' v FROM DUAL UNION ALL SELECT 2, 'c' FROM DUAL) s ON (d.id = s.id) WHEN MATCHED THEN UPDATE SET d.v = s.v WHEN NOT MATCHED THEN INSERT (id, v) VALUES (s.id, s.v)
SELECT id, v FROM rv_mt ORDER BY id
-- expect:
1 | b
2 | c
-- end

-- case: merge_update_where_and_insert_where
-- source: merge_upsert::merge_update_where_and_insert_where
-- setup: DELETE FROM rv_mt
-- setup: INSERT INTO rv_mt (id, v) VALUES (1, 'a')
-- setup: INSERT INTO rv_mt (id, v) VALUES (3, 'z')
-- setup: MERGE INTO rv_mt d USING (SELECT 1 id, 'b' v FROM DUAL UNION ALL SELECT 2, 'c' FROM DUAL UNION ALL SELECT 3, 'y' FROM DUAL UNION ALL SELECT 4, 'q' FROM DUAL) s ON (d.id = s.id) WHEN MATCHED THEN UPDATE SET d.v = s.v WHERE s.id <> 3 WHEN NOT MATCHED THEN INSERT (id, v) VALUES (s.id, s.v) WHERE s.id <> 4
SELECT id, v FROM rv_mt ORDER BY id
-- expect:
1 | b
2 | c
3 | z
-- end

-- case: merge_delete_only_updated_rows
-- source: merge_upsert::merge_delete_only_updated_rows
-- setup: DELETE FROM rv_mt
-- setup: INSERT INTO rv_mt (id, v) VALUES (1, 'a')
-- setup: MERGE INTO rv_mt d USING (SELECT 1 id, 'gone' v FROM DUAL UNION ALL SELECT 2, 'gone' FROM DUAL) s ON (d.id = s.id) WHEN MATCHED THEN UPDATE SET d.v = s.v DELETE WHERE d.v = 'gone' WHEN NOT MATCHED THEN INSERT (id, v) VALUES (s.id, s.v)
SELECT id, v FROM rv_mt ORDER BY id
-- expect:
2 | gone
-- end

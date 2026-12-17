# MySQL 8.4 corpus: advanced DML, upserts, assignment order, affected counts and auto-increment.

-- case: insert_default_keyword
-- setup: CREATE TABLE wr_def (a INT DEFAULT 7, b VARCHAR(5) DEFAULT 'x')
INSERT INTO wr_def VALUES (DEFAULT, DEFAULT)
-- differential
-- end

-- case: insert_default_values_empty
-- setup: CREATE TABLE wr_def2 (a INT DEFAULT 7, b VARCHAR(5) DEFAULT 'x')
INSERT INTO wr_def2 VALUES ()
-- differential
-- end

-- case: insert_set_multiple_columns
INSERT INTO teams SET id = 20, name = 'SetMulti'
-- differential
-- end

-- case: insert_select_self
INSERT INTO teams (id, name) SELECT id + 10, name FROM teams WHERE id = 1
-- differential
-- end

-- case: insert_row_alias_upsert
-- setup: CREATE TABLE wr_alias (id INT PRIMARY KEY, v VARCHAR(10))
-- setup: INSERT INTO wr_alias VALUES (1, 'old')
INSERT INTO wr_alias VALUES (1, 'new') AS incoming ON DUPLICATE KEY UPDATE v = incoming.v
-- differential
-- end

-- case: upsert_multiple_unique_conflicts
-- setup: CREATE TABLE wr_ups (id INT PRIMARY KEY, email VARCHAR(20) UNIQUE, hits INT)
-- setup: INSERT INTO wr_ups VALUES (1, 'a', 1), (2, 'b', 1)
INSERT INTO wr_ups VALUES (1, 'b', 5), (2, 'b', 6) ON DUPLICATE KEY UPDATE hits = VALUES(hits) + 1
-- differential
-- end

-- case: replace_multiple_unique_conflicts
-- setup: CREATE TABLE wr_rep (id INT PRIMARY KEY, email VARCHAR(20) UNIQUE, v INT)
-- setup: INSERT INTO wr_rep VALUES (1, 'a', 1), (2, 'b', 2)
REPLACE INTO wr_rep VALUES (1, 'b', 9)
-- differential
-- end

-- case: insert_ignore_multiple_warnings
-- setup: CREATE TABLE wr_ign (a INT PRIMARY KEY, b VARCHAR(3) NOT NULL)
INSERT IGNORE INTO wr_ign VALUES (1, 'abc'), (1, 'x'), (2, NULL), (3, 'toolong')
-- differential
-- end

-- case: upsert_unchanged_affected_rows
-- setup: CREATE TABLE wr_unch (id INT PRIMARY KEY, v INT)
-- setup: INSERT INTO wr_unch VALUES (1, 1)
INSERT INTO wr_unch VALUES (1, 1) ON DUPLICATE KEY UPDATE v = v
-- differential
-- end

-- case: upsert_changed_affected_rows
-- setup: CREATE TABLE wr_chg (id INT PRIMARY KEY, v INT)
-- setup: INSERT INTO wr_chg VALUES (1, 1)
INSERT INTO wr_chg VALUES (1, 2) ON DUPLICATE KEY UPDATE v = VALUES(v)
-- differential
-- end

-- case: update_assignment_order_left_to_right
-- setup: CREATE TABLE wr_uo (id INT PRIMARY KEY, team_id INT)
-- setup: INSERT INTO wr_uo VALUES (1, 1)
-- setup: UPDATE wr_uo SET id = id + 10, team_id = id WHERE id = 1
SELECT id, team_id FROM wr_uo
-- differential
-- end

-- case: update_self_reference_concatenation
-- setup: UPDATE people SET name = CONCAT(name, name) WHERE id = 1
SELECT name FROM people WHERE id = 1
-- differential
-- end

-- case: update_ignore_duplicate_key
-- setup: CREATE TABLE wr_ui (id INT PRIMARY KEY, email VARCHAR(20) UNIQUE)
-- setup: INSERT INTO wr_ui VALUES (1, 'a'), (2, 'b')
UPDATE IGNORE wr_ui SET email = 'a' WHERE id = 2
-- differential
-- end

-- case: update_late_failure_atomic
-- setup: CREATE TABLE wr_uf (id INT PRIMARY KEY, v TINYINT)
-- setup: INSERT INTO wr_uf VALUES (1, 1), (2, 2)
UPDATE wr_uf SET v = CASE WHEN id = 2 THEN 300 ELSE 10 END
-- differential
-- end

-- case: delete_multi_table_join
-- setup: DELETE p FROM people p JOIN teams t ON t.id = p.team_id WHERE t.name = 'Sales'
SELECT COUNT(*) FROM people
-- differential
-- end

-- case: auto_increment_increment_offset
-- setup: SET SESSION auto_increment_increment = 5
-- setup: SET SESSION auto_increment_offset = 2
-- setup: CREATE TABLE wr_ai (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(5))
-- setup: INSERT INTO wr_ai (v) VALUES ('a'), ('b'), ('c')
SELECT id FROM wr_ai ORDER BY id
-- differential
-- end

-- case: auto_increment_rollback_does_not_reuse
-- setup: CREATE TABLE wr_air (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(5))
-- setup: START TRANSACTION
-- setup: INSERT INTO wr_air (v) VALUES ('a')
-- setup: ROLLBACK
INSERT INTO wr_air (v) VALUES ('b')
-- differential
-- end

-- case: auto_increment_failed_insert_consumes_value
-- setup: CREATE TABLE wr_aif (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(5) UNIQUE)
-- setup: INSERT INTO wr_aif (v) VALUES ('a')
-- setup: INSERT IGNORE INTO wr_aif (v) VALUES ('a')
INSERT INTO wr_aif (v) VALUES ('b')
-- differential
-- end

-- case: auto_increment_alter_reset
-- setup: CREATE TABLE wr_aiar (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(5))
-- setup: INSERT INTO wr_aiar (v) VALUES ('a')
-- setup: ALTER TABLE wr_aiar AUTO_INCREMENT = 100
INSERT INTO wr_aiar (v) VALUES ('b')
-- differential
-- end

-- case: last_insert_id_expr_sets_session
-- setup: SELECT LAST_INSERT_ID(42)
SELECT LAST_INSERT_ID()
-- differential
-- end

-- case: insert_returning_not_mysql_syntax
INSERT INTO teams (id, name) VALUES (20, 'Returning') RETURNING id
-- differential
-- end

-- case: insert_set_empty_rejected
INSERT INTO teams SET ()
-- differential
-- end

-- case: replace_into_default_values
-- setup: CREATE TABLE wr_rd (id INT PRIMARY KEY DEFAULT 1, v VARCHAR(5) DEFAULT 'x')
-- setup: INSERT INTO wr_rd VALUES (1, 'old')
REPLACE INTO wr_rd VALUES (DEFAULT, DEFAULT)
-- differential
-- end

-- case: update_join_with_limit
-- setup: UPDATE people SET name = 'Limited' WHERE team_id = 1 ORDER BY id LIMIT 1
SELECT id, name FROM people ORDER BY id
-- differential
-- end

-- case: delete_with_subquery_self_reference
-- setup: DELETE FROM people WHERE team_id IN (SELECT id FROM teams WHERE name = 'Engineering')
SELECT COUNT(*) FROM people
-- differential
-- end

-- case: replace_missing_row_inserts
-- setup: CREATE TABLE wr_rm (id INT PRIMARY KEY, v VARCHAR(5))
REPLACE INTO wr_rm VALUES (9, 'new')
-- differential
-- end

-- case: on_duplicate_key_update_self_table
-- setup: CREATE TABLE wr_od (id INT PRIMARY KEY, hits INT DEFAULT 0)
-- setup: INSERT INTO wr_od VALUES (1, 0)
INSERT INTO wr_od VALUES (1, 0) ON DUPLICATE KEY UPDATE hits = wr_od.hits + 1
-- differential
-- end

-- case: insert_set_expression_and_default
-- setup: CREATE TABLE wr_s (id INT AUTO_INCREMENT PRIMARY KEY, a INT DEFAULT 7, b VARCHAR(9))
-- setup: INSERT INTO wr_s SET b = CONCAT('x', 1 + 1)
SELECT * FROM wr_s
-- differential
-- end

-- case: insert_set_column_twice
-- setup: CREATE TABLE wr_s (a INT, b INT)
INSERT INTO wr_s SET a = 1, a = 2
-- differential
-- end

-- case: insert_set_on_duplicate
-- setup: CREATE TABLE wr_s (id INT PRIMARY KEY, n INT)
-- setup: INSERT INTO wr_s VALUES (1, 1)
INSERT INTO wr_s SET id = 1, n = 5 ON DUPLICATE KEY UPDATE n = n + VALUES(n)
-- differential
-- end

-- case: insert_empty_rows_take_defaults
-- setup: CREATE TABLE wr_e (id INT AUTO_INCREMENT PRIMARY KEY, a INT DEFAULT 7)
INSERT INTO wr_e VALUES (), ()
-- differential
-- end

-- case: insert_empty_row_mandatory_column
-- setup: CREATE TABLE wr_e (a INT NOT NULL)
INSERT INTO wr_e VALUES ()
-- differential
-- end

-- case: auto_increment_series_after_explicit_key
-- setup: CREATE TABLE wr_k (id INT AUTO_INCREMENT PRIMARY KEY, v INT)
-- setup: INSERT INTO wr_k VALUES (6, 0)
-- setup: SET SESSION auto_increment_increment = 10
-- setup: SET SESSION auto_increment_offset = 3
-- setup: INSERT INTO wr_k (v) VALUES (1), (2)
SELECT id FROM wr_k ORDER BY id
-- differential
-- end

-- case: auto_increment_offset_past_increment
-- setup: SET SESSION auto_increment_increment = 2
-- setup: SET SESSION auto_increment_offset = 5
-- setup: CREATE TABLE wr_k (id INT AUTO_INCREMENT PRIMARY KEY, v INT)
-- setup: INSERT INTO wr_k (v) VALUES (1), (2)
SELECT id FROM wr_k ORDER BY id
-- differential
-- end

-- case: auto_increment_lowered_below_largest
-- setup: CREATE TABLE wr_k (id INT AUTO_INCREMENT PRIMARY KEY, v INT)
-- setup: INSERT INTO wr_k VALUES (50, 0)
-- setup: ALTER TABLE wr_k AUTO_INCREMENT = 10
-- setup: INSERT INTO wr_k (v) VALUES (1)
SELECT id FROM wr_k ORDER BY id
-- differential
-- end

-- case: auto_increment_lowered_after_delete
-- setup: CREATE TABLE wr_k (id INT AUTO_INCREMENT PRIMARY KEY, v INT)
-- setup: INSERT INTO wr_k VALUES (50, 0)
-- setup: DELETE FROM wr_k
-- setup: ALTER TABLE wr_k AUTO_INCREMENT = 10
-- setup: INSERT INTO wr_k (v) VALUES (1)
SELECT id FROM wr_k ORDER BY id
-- differential
-- end

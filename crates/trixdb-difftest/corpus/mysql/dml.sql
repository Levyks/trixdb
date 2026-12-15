# MySQL corpus: DML, constraints and transactions. No authored goldens: the reference server decides.

-- case: insert_reports_rows
INSERT INTO people VALUES (10, 'Z', 1), (11, 'Y', 2)
-- differential
-- end

-- case: insert_column_list
INSERT INTO people (id, name) VALUES (10, 'Z')
-- differential
-- end

-- case: insert_select
INSERT INTO people (id, name, team_id) SELECT id + 100, name, team_id FROM people
-- differential
-- end

-- case: insert_set_syntax
INSERT INTO teams SET id = 9, name = 'SetSyntax'
-- differential
-- end

-- case: insert_ignore_duplicate
INSERT IGNORE INTO teams VALUES (1, 'Dup')
-- differential
-- end

-- case: replace_into
REPLACE INTO teams VALUES (1, 'Replaced')
-- differential
-- end

-- case: on_duplicate_key_update
INSERT INTO teams VALUES (1, 'Dup') ON DUPLICATE KEY UPDATE name = 'Updated'
-- differential
-- end

-- case: duplicate_key_error
INSERT INTO teams VALUES (1, 'Dup')
-- differential
-- end

-- case: not_null_error
INSERT INTO teams VALUES (9, NULL)
-- differential
-- end

-- case: fk_violation
INSERT INTO people VALUES (9, 'Orphan', 99)
-- differential
-- end

-- case: fk_restrict_delete
DELETE FROM teams WHERE id = 1
-- differential
-- end

-- case: update_rows
UPDATE people SET name = 'X' WHERE team_id = 1
-- differential
-- end

-- case: update_no_change_count
UPDATE people SET name = name WHERE team_id = 1
-- differential
-- end

-- case: update_order_limit
UPDATE people SET team_id = 3 ORDER BY id LIMIT 2
-- differential
-- end

-- case: update_expression
UPDATE people SET id = id + 100
-- differential
-- end

-- case: update_join
UPDATE people p JOIN teams t ON t.id = p.team_id SET p.name = t.name WHERE t.id = 2
-- differential
-- end

-- case: delete_rows
DELETE FROM people WHERE team_id = 1
-- differential
-- end

-- case: delete_limit
DELETE FROM people ORDER BY id DESC LIMIT 1
-- differential
-- end

-- case: delete_all
DELETE FROM people
-- differential
-- end

-- case: truncate_table
TRUNCATE TABLE people
-- differential
-- end

-- case: insert_wrong_column_count
INSERT INTO teams VALUES (9)
-- differential
-- end

-- case: insert_unknown_column
INSERT INTO teams (id, nope) VALUES (9, 'x')
-- differential
-- end

-- case: select_unknown_table
SELECT * FROM missing_table
-- differential
-- end

-- case: select_unknown_column
SELECT missing FROM teams
-- differential
-- end

-- case: syntax_error
SELEC 1
-- differential
-- end

-- case: rollback_discards
-- setup: START TRANSACTION
-- setup: INSERT INTO teams VALUES (9, 'R')
-- setup: ROLLBACK
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: commit_keeps
-- setup: START TRANSACTION
-- setup: INSERT INTO teams VALUES (9, 'R')
-- setup: COMMIT
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: savepoint_rollback
-- setup: START TRANSACTION
-- setup: INSERT INTO teams VALUES (9, 'A')
-- setup: SAVEPOINT s1
-- setup: INSERT INTO teams VALUES (10, 'B')
-- setup: ROLLBACK TO SAVEPOINT s1
-- setup: COMMIT
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: autocommit_off_then_rollback
-- setup: SET autocommit = 0
-- setup: INSERT INTO teams VALUES (9, 'A')
-- setup: ROLLBACK
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: auto_increment
-- setup: CREATE TABLE ai (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(5))
-- setup: INSERT INTO ai (v) VALUES ('a'), ('b')
-- setup: INSERT INTO ai (v) VALUES ('c')
SELECT * FROM ai ORDER BY id
-- differential
-- end

-- case: last_insert_id
-- setup: CREATE TABLE ai (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(5))
-- setup: INSERT INTO ai (v) VALUES ('a'), ('b')
SELECT LAST_INSERT_ID()
-- differential
-- end

-- case: auto_increment_explicit
-- setup: CREATE TABLE ai (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(5))
-- setup: INSERT INTO ai VALUES (10, 'a')
-- setup: INSERT INTO ai (v) VALUES ('b')
SELECT * FROM ai ORDER BY id
-- differential
-- end

-- case: row_count_after_update
-- setup: UPDATE people SET name = 'Q' WHERE team_id = 1
SELECT ROW_COUNT()
-- differential
-- end

-- case: select_for_update
SELECT name FROM people WHERE id = 1 FOR UPDATE
-- differential
-- end

-- case: multi_row_insert_atomic
INSERT INTO teams VALUES (9, 'a'), (1, 'dup')
-- differential
-- end

-- case: strict_mode_string_to_int
INSERT INTO teams VALUES ('abc', 'x')
-- differential
-- end

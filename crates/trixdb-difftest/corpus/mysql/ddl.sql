# MySQL corpus: DDL. No authored goldens: the reference server decides.

-- case: create_table_basic
-- setup: CREATE TABLE t1 (a INT, b VARCHAR(10))
SELECT COUNT(*) FROM t1
-- differential
-- end

-- case: create_table_if_not_exists
-- setup: CREATE TABLE t1 (a INT)
-- setup: CREATE TABLE IF NOT EXISTS t1 (a INT)
SELECT COUNT(*) FROM t1
-- differential
-- end

-- case: create_existing_table
CREATE TABLE teams (a INT)
-- differential
-- end

-- case: drop_table
-- setup: DROP TABLE people
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: drop_if_exists
DROP TABLE IF EXISTS nope
-- differential
-- end

-- case: drop_missing
DROP TABLE nope
-- differential
-- end

-- case: create_table_like
-- setup: CREATE TABLE teams2 LIKE teams
SELECT COUNT(*) FROM teams2
-- differential
-- end

-- case: create_table_as_select
-- setup: CREATE TABLE t2 AS SELECT id, name FROM teams WHERE id < 3
SELECT * FROM t2 ORDER BY id
-- differential
-- end

-- case: alter_add_column
-- setup: ALTER TABLE teams ADD COLUMN note VARCHAR(10) DEFAULT 'n'
SELECT * FROM teams ORDER BY id
-- differential
-- end

-- case: alter_drop_column
-- setup: ALTER TABLE teams DROP COLUMN name
SELECT * FROM teams ORDER BY id
-- differential
-- end

-- case: alter_rename_column
-- setup: ALTER TABLE teams RENAME COLUMN name TO label
SELECT label FROM teams ORDER BY id
-- differential
-- end

-- case: alter_modify_column
-- setup: ALTER TABLE teams MODIFY COLUMN name VARCHAR(500)
SELECT * FROM teams ORDER BY id
-- differential
-- end

-- case: rename_table
-- setup: RENAME TABLE teams TO squads
SELECT COUNT(*) FROM squads
-- differential
-- end

-- case: create_index
-- setup: CREATE INDEX idx_name ON teams (name)
SELECT name FROM teams WHERE name = 'Sales'
-- differential
-- end

-- case: unique_index_violation
-- setup: CREATE UNIQUE INDEX uq_name ON teams (name)
INSERT INTO teams VALUES (9, 'Sales')
-- differential
-- end

-- case: drop_index
-- setup: CREATE INDEX idx_name ON teams (name)
-- setup: DROP INDEX idx_name ON teams
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: composite_primary_key
-- setup: CREATE TABLE cp (a INT, b INT, PRIMARY KEY (a, b))
-- setup: INSERT INTO cp VALUES (1, 1), (1, 2)
SELECT * FROM cp ORDER BY a, b
-- differential
-- end

-- case: composite_pk_duplicate
-- setup: CREATE TABLE cp (a INT, b INT, PRIMARY KEY (a, b))
-- setup: INSERT INTO cp VALUES (1, 1)
INSERT INTO cp VALUES (1, 1)
-- differential
-- end

-- case: check_constraint
-- setup: CREATE TABLE ck (a INT CHECK (a > 0))
INSERT INTO ck VALUES (-1)
-- differential
-- end

-- case: foreign_key_cascade
-- setup: CREATE TABLE parent (id INT PRIMARY KEY)
-- setup: CREATE TABLE child (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES parent(id) ON DELETE CASCADE)
-- setup: INSERT INTO parent VALUES (1)
-- setup: INSERT INTO child VALUES (1, 1), (2, 1)
-- setup: DELETE FROM parent WHERE id = 1
SELECT COUNT(*) FROM child
-- differential
-- end

-- case: foreign_key_set_null
-- setup: CREATE TABLE parent (id INT PRIMARY KEY)
-- setup: CREATE TABLE child (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES parent(id) ON DELETE SET NULL)
-- setup: INSERT INTO parent VALUES (1)
-- setup: INSERT INTO child VALUES (1, 1)
-- setup: DELETE FROM parent WHERE id = 1
SELECT p FROM child
-- differential
-- end

-- case: create_view
-- setup: CREATE VIEW v AS SELECT id, name FROM teams WHERE id > 1
SELECT * FROM v ORDER BY id
-- differential
-- end

-- case: create_or_replace_view
-- setup: CREATE VIEW v AS SELECT id FROM teams
-- setup: CREATE OR REPLACE VIEW v AS SELECT id, name FROM teams
SELECT * FROM v ORDER BY id
-- differential
-- end

-- case: drop_view
-- setup: CREATE VIEW v AS SELECT id FROM teams
-- setup: DROP VIEW v
SELECT * FROM v
-- differential
-- end

-- case: temporary_table
-- setup: CREATE TEMPORARY TABLE tmp (a INT)
-- setup: INSERT INTO tmp VALUES (1)
SELECT * FROM tmp
-- differential
-- end

-- case: generated_column
-- setup: CREATE TABLE gc (a INT, b INT AS (a * 2))
-- setup: INSERT INTO gc (a) VALUES (1), (2)
SELECT a, b FROM gc ORDER BY a
-- differential
-- end

-- case: table_options
-- setup: CREATE TABLE t3 (a INT) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COMMENT='x'
SELECT COUNT(*) FROM t3
-- differential
-- end

-- case: column_comment_unsigned
-- setup: CREATE TABLE t4 (a INT UNSIGNED NOT NULL COMMENT 'c', b INT)
-- setup: INSERT INTO t4 VALUES (1, 2)
SELECT * FROM t4
-- differential
-- end

-- case: drop_referenced_table
DROP TABLE teams
-- differential
-- end

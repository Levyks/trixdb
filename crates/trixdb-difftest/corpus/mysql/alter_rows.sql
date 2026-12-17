# MySQL 8.4 corpus: ALTER TABLE on populated tables, with what later statements see.

-- case: add_mandatory_fills_zero
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
-- setup: ALTER TABLE al ADD COLUMN m INT NOT NULL, ADD COLUMN s VARCHAR(5) NOT NULL FIRST
SELECT * FROM al ORDER BY id
-- differential
-- end

-- case: add_after_key_column_keeps_indexes
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
-- setup: ALTER TABLE al ADD COLUMN m INT DEFAULT 9 AFTER id
-- setup: INSERT INTO al (id, v, n) VALUES (3, 'c', 7)
SELECT id, m, v FROM al WHERE n = 7
-- differential
-- end

-- case: add_first_unique_still_checked
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
-- setup: ALTER TABLE al ADD COLUMN m INT FIRST
INSERT INTO al (id, v) VALUES (3, 'a')
-- differential
-- end

-- case: add_position_unknown
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
ALTER TABLE al ADD COLUMN m INT AFTER nope
-- differential
-- end

-- case: modify_drops_unsaid_properties
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
-- setup: ALTER TABLE al MODIFY v VARCHAR(9)
-- setup: INSERT INTO al (id, n) VALUES (3, 3)
SELECT * FROM al ORDER BY id
-- differential
-- end

-- case: modify_converts_values
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
-- setup: ALTER TABLE al MODIFY n VARCHAR(10)
-- setup: INSERT INTO al VALUES (3, 'c', 'x')
SELECT * FROM al ORDER BY id
-- differential
-- end

-- case: modify_refuses_unconvertible
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
ALTER TABLE al MODIFY v INT
-- differential
-- end

-- case: modify_refuses_null
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
ALTER TABLE al MODIFY n INT NOT NULL
-- differential
-- end

-- case: modify_moves_first
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
-- setup: ALTER TABLE al MODIFY n INT FIRST
-- setup: INSERT INTO al VALUES (5, 3, 'c')
SELECT * FROM al ORDER BY id
-- differential
-- end

-- case: modify_moves_after
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
-- setup: ALTER TABLE al MODIFY id INT AFTER n
SELECT * FROM al ORDER BY id
-- differential
-- end

-- case: change_renames_retypes_and_moves
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
-- setup: ALTER TABLE al CHANGE n nn BIGINT DEFAULT 4 AFTER id
-- setup: INSERT INTO al (id, v) VALUES (3, 'c')
SELECT * FROM al ORDER BY id
-- differential
-- end

-- case: change_to_existing_name
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
ALTER TABLE al CHANGE n id INT
-- differential
-- end

-- case: change_unknown
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
ALTER TABLE al CHANGE nope x INT
-- differential
-- end

-- case: drop_index_and_key
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
-- setup: ALTER TABLE al DROP INDEX kn, DROP KEY un
-- setup: INSERT INTO al VALUES (3, 'a', 1)
SELECT * FROM al ORDER BY id
-- differential
-- end

-- case: drop_index_missing
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
ALTER TABLE al DROP INDEX nope
-- differential
-- end

-- case: drop_constraint_missing
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
ALTER TABLE al DROP CONSTRAINT nope
-- differential
-- end

-- case: moved_parent_key_still_referenced
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
-- setup: CREATE TABLE al_c (p INT, FOREIGN KEY (p) REFERENCES al (id))
-- setup: ALTER TABLE al ADD COLUMN m INT FIRST
-- setup: INSERT INTO al_c VALUES (2)
DELETE FROM al WHERE id = 2
-- differential
-- end

-- case: rename_column_and_table
-- setup: CREATE TABLE al (id INT PRIMARY KEY, v VARCHAR(5) NOT NULL DEFAULT 'q', n INT, KEY kn (n), UNIQUE KEY un (v))
-- setup: INSERT INTO al VALUES (1, 'a', 1), (2, 'b', NULL)
-- setup: ALTER TABLE al RENAME COLUMN n TO nn, RENAME TO al2
SELECT * FROM al2 ORDER BY id
-- differential
-- end

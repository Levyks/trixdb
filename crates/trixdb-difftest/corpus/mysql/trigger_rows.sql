# MySQL 8.4 corpus: triggers. The log table records which rows fired, in order.

-- case: insert_generated_id_seen_after_only
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER bi BEFORE INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bi:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER ai AFTER INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ai:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER bu BEFORE UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bu:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER au AFTER UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('au:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER bd BEFORE DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bd:', OLD.id, OLD.v))
-- setup: CREATE TRIGGER ad AFTER DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ad:', OLD.id, OLD.v))
INSERT INTO tg_t (v) VALUES ('x'), ('y')
-- differential
-- end

-- case: update_unchanged_row_still_fires
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER bi BEFORE INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bi:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER ai AFTER INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ai:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER bu BEFORE UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bu:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER au AFTER UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('au:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER bd BEFORE DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bd:', OLD.id, OLD.v))
-- setup: CREATE TRIGGER ad AFTER DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ad:', OLD.id, OLD.v))
UPDATE tg_t SET v = v WHERE id < 3
-- differential
-- end

-- case: delete_rows
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER bi BEFORE INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bi:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER ai AFTER INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ai:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER bu BEFORE UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bu:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER au AFTER UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('au:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER bd BEFORE DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bd:', OLD.id, OLD.v))
-- setup: CREATE TRIGGER ad AFTER DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ad:', OLD.id, OLD.v))
DELETE FROM tg_t WHERE id > 1
-- differential
-- end

-- case: replace_existing_row
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER bi BEFORE INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bi:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER ai AFTER INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ai:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER bu BEFORE UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bu:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER au AFTER UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('au:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER bd BEFORE DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bd:', OLD.id, OLD.v))
-- setup: CREATE TRIGGER ad AFTER DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ad:', OLD.id, OLD.v))
REPLACE INTO tg_t VALUES (2, 'r', 9)
-- differential
-- end

-- case: replace_new_row
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER bi BEFORE INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bi:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER ai AFTER INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ai:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER bu BEFORE UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bu:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER au AFTER UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('au:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER bd BEFORE DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bd:', OLD.id, OLD.v))
-- setup: CREATE TRIGGER ad AFTER DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ad:', OLD.id, OLD.v))
REPLACE INTO tg_t VALUES (9, 'r', 9)
-- differential
-- end

-- case: upsert_update_branch
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER bi BEFORE INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bi:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER ai AFTER INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ai:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER bu BEFORE UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bu:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER au AFTER UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('au:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER bd BEFORE DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bd:', OLD.id, OLD.v))
-- setup: CREATE TRIGGER ad AFTER DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ad:', OLD.id, OLD.v))
INSERT INTO tg_t VALUES (2, 'q', 1) ON DUPLICATE KEY UPDATE v = 'upd'
-- differential
-- end

-- case: upsert_insert_branch
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER bi BEFORE INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bi:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER ai AFTER INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ai:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER bu BEFORE UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bu:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER au AFTER UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('au:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER bd BEFORE DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bd:', OLD.id, OLD.v))
-- setup: CREATE TRIGGER ad AFTER DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ad:', OLD.id, OLD.v))
INSERT INTO tg_t VALUES (8, 'q', 1) ON DUPLICATE KEY UPDATE v = 'upd'
-- differential
-- end

-- case: insert_ignore_duplicate
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER bi BEFORE INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bi:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER ai AFTER INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ai:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER bu BEFORE UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bu:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER au AFTER UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('au:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER bd BEFORE DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bd:', OLD.id, OLD.v))
-- setup: CREATE TRIGGER ad AFTER DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ad:', OLD.id, OLD.v))
INSERT IGNORE INTO tg_t VALUES (2, 'q', 1), (7, 'k', 1)
-- differential
-- end

-- case: truncate_does_not_fire
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER bi BEFORE INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bi:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER ai AFTER INSERT ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ai:', NEW.id, NEW.v))
-- setup: CREATE TRIGGER bu BEFORE UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bu:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER au AFTER UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('au:', OLD.v, NEW.v))
-- setup: CREATE TRIGGER bd BEFORE DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('bd:', OLD.id, OLD.v))
-- setup: CREATE TRIGGER ad AFTER DELETE ON tg_t FOR EACH ROW INSERT INTO tg_l (m) VALUES (CONCAT('ad:', OLD.id, OLD.v))
TRUNCATE TABLE tg_t
-- differential
-- end

-- case: order_by_creation
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER z1 BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.v = CONCAT(NEW.v, '1')
-- setup: CREATE TRIGGER a2 BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.v = CONCAT(NEW.v, '2')
INSERT INTO tg_t (v) VALUES ('x')
-- differential
-- end

-- case: order_follows_precedes
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER t1 BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.v = CONCAT(NEW.v, '1')
-- setup: CREATE TRIGGER t2 BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.v = CONCAT(NEW.v, '2')
-- setup: CREATE TRIGGER t0 BEFORE INSERT ON tg_t FOR EACH ROW PRECEDES t1 SET NEW.v = CONCAT(NEW.v, '0')
-- setup: CREATE TRIGGER tm BEFORE INSERT ON tg_t FOR EACH ROW FOLLOWS t1 SET NEW.v = CONCAT(NEW.v, 'm')
INSERT INTO tg_t (v) VALUES ('x')
-- differential
-- end

-- case: order_closes_after_drop
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER t1 BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.v = CONCAT(NEW.v, '1')
-- setup: CREATE TRIGGER t2 BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.v = CONCAT(NEW.v, '2')
-- setup: CREATE TRIGGER t3 BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.v = CONCAT(NEW.v, '3')
-- setup: DROP TRIGGER t2
-- setup: CREATE TRIGGER t4 BEFORE INSERT ON tg_t FOR EACH ROW FOLLOWS t1 SET NEW.v = CONCAT(NEW.v, 'n')
INSERT INTO tg_t (v) VALUES ('x')
-- differential
-- end

-- case: fills_not_null_column
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.n = 5
INSERT INTO tg_t (v, n) VALUES ('x', NULL)
-- differential
-- end

-- case: null_into_not_null_column
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.n = NULL
INSERT INTO tg_t (v) VALUES ('x')
-- differential
-- end

-- case: assigned_value_too_long
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.v = REPEAT('x', 20)
INSERT INTO tg_t (v) VALUES ('x')
-- differential
-- end

-- case: signal_rejects_and_undoes_statement
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW BEGIN INSERT INTO tg_l (m) VALUES (NEW.v); IF NEW.v = 'bad' THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'no'; END IF; END
INSERT INTO tg_t (v) VALUES ('ok'), ('bad')
-- differential
-- end

-- case: after_failure_undoes_row
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER tg AFTER UPDATE ON tg_t FOR EACH ROW INSERT INTO tg_l (seq, m) VALUES (1, 'dup')
UPDATE tg_t SET v = 'z'
-- differential
-- end

-- case: reads_own_table
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.n = (SELECT COUNT(*) FROM tg_t)
INSERT INTO tg_t (v) VALUES ('x')
-- differential
-- end

-- case: writes_own_table_refused
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW UPDATE tg_t SET v = 'q'
INSERT INTO tg_t (v) VALUES ('x')
-- differential
-- end

-- case: accumulates_user_variable
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: SET @s = 0
-- setup: CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW SET @s = @s + NEW.n
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
SELECT @s
-- differential
-- end

-- case: calls_procedure
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE PROCEDURE tg_p(x INT) INSERT INTO tg_l (m) VALUES (x)
-- setup: CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW CALL tg_p(NEW.n)
-- setup: INSERT INTO tg_t (v, n) VALUES ('x', 77)
SELECT m FROM tg_l
-- differential
-- end

-- case: calls_function
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE FUNCTION tg_f(x INT) RETURNS INT DETERMINISTIC RETURN x * 10
-- setup: CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.n = tg_f(NEW.n)
-- setup: INSERT INTO tg_t (v, n) VALUES ('x', 7)
SELECT n FROM tg_t
-- differential
-- end

-- case: fires_in_chain
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)
-- setup: CREATE TABLE tg_2 (a INT)
-- setup: CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW INSERT INTO tg_2 VALUES (NEW.n)
-- setup: CREATE TRIGGER tg2 AFTER INSERT ON tg_2 FOR EACH ROW INSERT INTO tg_l (m) VALUES (NEW.a)
-- setup: INSERT INTO tg_t (v, n) VALUES ('x', 5)
SELECT m FROM tg_l
-- differential
-- end

-- case: cascade_does_not_fire
-- setup: CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))
-- setup: CREATE TABLE tg_p (id INT PRIMARY KEY)
-- setup: CREATE TABLE tg_c (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES tg_p (id) ON DELETE CASCADE)
-- setup: INSERT INTO tg_p VALUES (1)
-- setup: INSERT INTO tg_c VALUES (1, 1)
-- setup: CREATE TRIGGER tgc AFTER DELETE ON tg_c FOR EACH ROW INSERT INTO tg_l (m) VALUES ('child')
-- setup: DELETE FROM tg_p
SELECT (SELECT COUNT(*) FROM tg_c), (SELECT COUNT(*) FROM tg_l)
-- differential
-- end

-- case: follows_renamed_table
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.v = UPPER(NEW.v)
-- setup: RENAME TABLE tg_t TO tg_r
-- setup: INSERT INTO tg_r (v) VALUES ('x')
SELECT v FROM tg_r
-- differential
-- end

-- case: gone_with_table
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.v = UPPER(NEW.v)
-- setup: DROP TABLE tg_t
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
DROP TRIGGER tg
-- differential
-- end

-- case: create_missing_table
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
CREATE TRIGGER tg BEFORE INSERT ON nope FOR EACH ROW SET NEW.a = 1
-- differential
-- end

-- case: create_unknown_column
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW SET NEW.nope = 1
-- differential
-- end

-- case: create_set_new_after
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
CREATE TRIGGER tg AFTER INSERT ON tg_t FOR EACH ROW SET NEW.v = 1
-- differential
-- end

-- case: create_set_old
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
CREATE TRIGGER tg BEFORE UPDATE ON tg_t FOR EACH ROW SET OLD.v = 1
-- differential
-- end

-- case: create_old_on_insert
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW SET @a = OLD.v
-- differential
-- end

-- case: create_new_on_delete
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
CREATE TRIGGER tg BEFORE DELETE ON tg_t FOR EACH ROW SET @a = NEW.v
-- differential
-- end

-- case: create_unknown_sibling
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW FOLLOWS nope SET @a = 1
-- differential
-- end

-- case: create_result_set
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW SELECT 1
-- differential
-- end

-- case: create_commit
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW COMMIT
-- differential
-- end

-- case: create_dynamic_sql
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW PREPARE s FROM 'SELECT 1'
-- differential
-- end

-- case: create_exists
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW SET @a = 1
CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW SET @a = 2
-- differential
-- end

-- case: create_on_view
-- setup: CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)
-- setup: CREATE VIEW tg_v AS SELECT * FROM tg_t
CREATE TRIGGER tg BEFORE INSERT ON tg_v FOR EACH ROW SET @a = 1
-- differential
-- end

-- case: drop_if_exists_missing
DROP TRIGGER IF EXISTS nope
-- differential
-- end

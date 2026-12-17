# MySQL 8.4 corpus: native stored programs, triggers and events.

-- case: create_procedure_select_resultset
-- setup: CREATE PROCEDURE p_sel() SELECT 42 AS answer
CALL p_sel()
-- differential
-- end

-- case: create_procedure_begin_end
-- setup: CREATE PROCEDURE p_begin() BEGIN SELECT 1 AS one; END
CALL p_begin()
-- differential
-- end

-- case: procedure_in_out_inout
-- setup: CREATE PROCEDURE p_io(IN a INT, OUT b INT, INOUT c INT) BEGIN SET b = a + 1; SET c = c + a; END
-- setup: SET @b = 0
-- setup: SET @c = 10
-- setup: CALL p_io(5, @b, @c)
SELECT @b, @c
-- differential
-- end

-- case: procedure_local_variables_loops
-- setup: CREATE PROCEDURE p_loop(IN n INT, OUT s INT) BEGIN DECLARE i INT DEFAULT 1; DECLARE acc INT DEFAULT 0; myloop: LOOP IF i > n THEN LEAVE myloop; END IF; SET acc = acc + i; SET i = i + 1; END LOOP; SET s = acc; END
-- setup: SET @s = 0
-- setup: CALL p_loop(5, @s)
SELECT @s
-- differential
-- end

-- case: procedure_while_repeat_iterate
-- setup: CREATE PROCEDURE p_wr(IN n INT, OUT odds INT) BEGIN DECLARE i INT DEFAULT 0; DECLARE c INT DEFAULT 0; mywhile: WHILE i < n DO SET i = i + 1; IF MOD(i, 2) = 0 THEN ITERATE mywhile; END IF; SET c = c + 1; END WHILE mywhile; SET odds = c; END
-- setup: SET @odds = 0
-- setup: CALL p_wr(6, @odds)
SELECT @odds
-- differential
-- end

-- case: procedure_cursor_fetch_loop
-- setup: CREATE TABLE rc_t (v INT)
-- setup: INSERT INTO rc_t VALUES (1), (2), (3)
-- setup: CREATE PROCEDURE p_cur(OUT total INT) BEGIN DECLARE v INT; DECLARE done INT DEFAULT 0; DECLARE cur CURSOR FOR SELECT v FROM rc_t; DECLARE CONTINUE HANDLER FOR NOT FOUND SET done = 1; SET total = 0; OPEN cur; read_loop: LOOP FETCH cur INTO v; IF done = 1 THEN LEAVE read_loop; END IF; SET total = total + v; END LOOP; CLOSE cur; END
-- setup: SET @total = 0
-- setup: CALL p_cur(@total)
SELECT @total
-- differential
-- end

-- case: procedure_exit_handler_sqlexception
-- setup: CREATE PROCEDURE p_exh(OUT status INT) BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION SET status = 999; INSERT INTO teams VALUES (1, 'Duplicate'); SET status = 1; END
-- setup: SET @status = 0
-- setup: CALL p_exh(@status)
SELECT @status
-- differential
-- end

-- case: procedure_signal_sqlstate
-- setup: CREATE PROCEDURE p_signal() BEGIN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'boom'; END
CALL p_signal()
-- differential
-- end

-- case: procedure_resignal_handler
-- setup: CREATE PROCEDURE p_inner() BEGIN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'inner'; END
-- setup: CREATE PROCEDURE p_outer() BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION RESIGNAL; CALL p_inner(); END
CALL p_outer()
-- differential
-- end

-- case: procedure_get_diagnostics
-- setup: CREATE TABLE gd_t (a INT PRIMARY KEY)
-- setup: INSERT INTO gd_t VALUES (1)
-- setup: CREATE PROCEDURE p_diag(OUT code INT) BEGIN DECLARE CONTINUE HANDLER FOR SQLEXCEPTION GET DIAGNOSTICS CONDITION 1 code = MYSQL_ERRNO; INSERT INTO gd_t VALUES (1); END
-- setup: SET @code = 0
-- setup: CALL p_diag(@code)
SELECT @code
-- differential
-- end

-- case: procedure_prepare_dynamic_sql
-- setup: CREATE PROCEDURE p_dyn(IN t VARCHAR(20)) BEGIN SET @stmt = CONCAT('SELECT COUNT(*) FROM ', t); PREPARE st FROM @stmt; EXECUTE st; DEALLOCATE PREPARE st; END
CALL p_dyn('teams')
-- differential
-- end

-- case: procedure_drop_after_create
-- setup: CREATE PROCEDURE p_drop() SELECT 1
-- setup: DROP PROCEDURE p_drop
CALL p_drop()
-- differential
-- end

-- case: call_missing_procedure
CALL no_such_procedure()
-- differential
-- end

-- case: create_function_deterministic_scalar
-- setup: CREATE FUNCTION f_det(x INT) RETURNS INT DETERMINISTIC RETURN x * 2
SELECT f_det(21)
-- differential
-- end

-- case: function_used_in_select_table
-- setup: CREATE FUNCTION f_det2(x INT) RETURNS INT DETERMINISTIC RETURN x * 2
SELECT id, f_det2(id) FROM teams ORDER BY id
-- differential
-- end

-- case: function_reads_sql
-- setup: CREATE FUNCTION f_count() RETURNS INT READS SQL DATA RETURN (SELECT COUNT(*) FROM teams)
SELECT f_count()
-- differential
-- end

-- case: function_in_insert_values
-- setup: CREATE FUNCTION f_plus(x INT) RETURNS INT DETERMINISTIC RETURN x + 1
INSERT INTO teams VALUES (90, CONCAT('T', f_plus(1)))
-- differential
-- end

-- case: function_drop_missing
DROP FUNCTION no_such_function
-- differential
-- end

-- case: show_create_procedure
-- setup: CREATE PROCEDURE p_show() SELECT 1
SHOW CREATE PROCEDURE p_show
-- differential
-- end

-- case: show_procedure_status
-- setup: CREATE PROCEDURE p_status() SELECT 1
-- clock: 5, 6
SHOW PROCEDURE STATUS LIKE 'p_status'
-- differential
-- end

-- case: trigger_before_insert_rewrites_new
-- setup: CREATE TRIGGER trg_bi BEFORE INSERT ON teams FOR EACH ROW SET NEW.name = UPPER(NEW.name)
INSERT INTO teams VALUES (90, 'lower')
-- differential
-- end

-- case: trigger_after_insert_logs
-- setup: CREATE TABLE trg_log (msg VARCHAR(40))
-- setup: CREATE TRIGGER trg_ai AFTER INSERT ON teams FOR EACH ROW INSERT INTO trg_log VALUES (CONCAT('ins:', NEW.id))
INSERT INTO teams VALUES (90, 'Logged')
-- differential
-- end

-- case: trigger_before_update_old_new
-- setup: CREATE TRIGGER trg_bu BEFORE UPDATE ON teams FOR EACH ROW SET NEW.name = CONCAT(NEW.name, ':', OLD.name)
UPDATE teams SET name = 'Changed' WHERE id = 1
-- differential
-- end

-- case: trigger_after_delete_logs
-- setup: CREATE TABLE trg_del_log (old_id INT)
-- setup: CREATE TRIGGER trg_ad AFTER DELETE ON teams FOR EACH ROW INSERT INTO trg_del_log VALUES (OLD.id)
DELETE FROM teams WHERE id = 3
-- differential
-- end

-- case: trigger_drop_missing
DROP TRIGGER no_such_trigger
-- differential
-- end

-- case: show_triggers
-- setup: CREATE TRIGGER trg_show BEFORE INSERT ON teams FOR EACH ROW SET NEW.name = NEW.name
-- clock: 5
SHOW TRIGGERS
-- differential
-- end

-- case: create_event_one_time
-- setup: CREATE EVENT ev_once ON SCHEDULE AT CURRENT_TIMESTAMP + INTERVAL 1 HOUR DO UPDATE people SET name = 'Event' WHERE id = 1
SELECT COUNT(*) FROM people
-- differential
-- end

-- case: show_events
-- setup: CREATE EVENT ev_show ON SCHEDULE AT CURRENT_TIMESTAMP + INTERVAL 1 HOUR DO SET @ev = 1
-- clock: 5
SHOW EVENTS
-- differential
-- end

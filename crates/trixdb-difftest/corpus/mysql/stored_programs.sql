# MySQL 8.4 corpus: the stored language itself. A CALL compares every result set.

-- case: handler_continue_resumes_inside_loop
-- setup: CREATE TABLE sp_t (a INT PRIMARY KEY, b VARCHAR(3))
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE i INT DEFAULT 0; DECLARE n INT DEFAULT 0; DECLARE CONTINUE HANDLER FOR SQLEXCEPTION SET n = n + 1; WHILE i < 4 DO SET i = i + 1; INSERT INTO sp_t VALUES (i DIV 2, 'x'); END WHILE; SELECT i, n; SELECT a FROM sp_t ORDER BY a; END
CALL sp_x()
-- differential
-- end

-- case: handler_number_before_state_before_class
-- setup: CREATE TABLE sp_t (a INT PRIMARY KEY, b VARCHAR(3))
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE EXIT HANDLER FOR SQLSTATE '23000' SELECT 'state'; DECLARE EXIT HANDLER FOR 1062 SELECT 'number'; DECLARE EXIT HANDLER FOR SQLEXCEPTION SELECT 'class'; INSERT INTO sp_t VALUES (1, 'a'); INSERT INTO sp_t VALUES (1, 'a'); SELECT 'unreached'; END
CALL sp_x()
-- differential
-- end

-- case: handler_inner_block_wins
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION SELECT 'outer'; BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION SELECT 'inner'; SELECT * FROM sp_missing; END; SELECT 'after inner'; END
CALL sp_x()
-- differential
-- end

-- case: handler_body_failure_goes_outward
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION SELECT 'outer'; BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION SELECT * FROM sp_missing2; SELECT * FROM sp_missing; END; SELECT 'unreached'; END
CALL sp_x()
-- differential
-- end

-- case: handler_condition_in_if_skips_statement
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE CONTINUE HANDLER FOR SQLEXCEPTION SELECT 'handled'; IF (SELECT a FROM sp_missing) THEN SELECT 'then'; ELSE SELECT 'else'; END IF; SELECT 'next'; END
CALL sp_x()
-- differential
-- end

-- case: handler_named_condition
-- setup: CREATE TABLE sp_t (a INT PRIMARY KEY, b VARCHAR(3))
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE dup CONDITION FOR SQLSTATE '23000'; DECLARE EXIT HANDLER FOR dup SELECT 'dup'; INSERT INTO sp_t VALUES (1, 'a'), (1, 'b'); END
CALL sp_x()
-- differential
-- end

-- case: handler_not_found_on_select_into
-- setup: CREATE TABLE sp_t (a INT PRIMARY KEY, b VARCHAR(3))
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE v INT DEFAULT 1; DECLARE CONTINUE HANDLER FOR NOT FOUND SET v = 99; SELECT a INTO v FROM sp_t WHERE a = 5; SELECT v; END
CALL sp_x()
-- differential
-- end

-- case: handler_sqlwarning_on_signal
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE CONTINUE HANDLER FOR SQLWARNING SELECT 'warned'; SIGNAL SQLSTATE '01000' SET MESSAGE_TEXT = 'w'; SELECT 'after'; END
CALL sp_x()
-- differential
-- end

-- case: handled_results_then_failure
-- setup: CREATE TABLE sp_t (a INT PRIMARY KEY, b VARCHAR(3))
-- setup: CREATE PROCEDURE sp_x() BEGIN SELECT 'first'; SELECT 'second'; INSERT INTO sp_t VALUES (1, 'a'), (1, 'b'); END
CALL sp_x()
-- differential
-- end

-- case: signal_warning_does_not_stop
-- setup: CREATE PROCEDURE sp_x() BEGIN SIGNAL SQLSTATE '01000'; SELECT 'after'; END
CALL sp_x()
-- differential
-- end

-- case: signal_not_found_stops
-- setup: CREATE PROCEDURE sp_x() BEGIN SIGNAL SQLSTATE '02000'; SELECT 'unreached'; END
CALL sp_x()
-- differential
-- end

-- case: signal_chosen_number
-- setup: CREATE PROCEDURE sp_x() BEGIN SIGNAL SQLSTATE '45000' SET MYSQL_ERRNO = 5001, MESSAGE_TEXT = 'mine'; END
CALL sp_x()
-- differential
-- end

-- case: resignal_changes_number
-- setup: CREATE TABLE sp_t (a INT PRIMARY KEY, b VARCHAR(3))
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION RESIGNAL SET MYSQL_ERRNO = 7777; INSERT INTO sp_t VALUES (1, 'a'), (1, 'b'); END
CALL sp_x()
-- differential
-- end

-- case: resignal_outside_handler
-- setup: CREATE PROCEDURE sp_x() BEGIN RESIGNAL; END
CALL sp_x()
-- differential
-- end

-- case: get_diagnostics_items
-- setup: CREATE TABLE sp_t (a INT PRIMARY KEY, b VARCHAR(3))
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE n, rc, e INT; DECLARE s CHAR(5); DECLARE m VARCHAR(200); DECLARE CONTINUE HANDLER FOR SQLEXCEPTION BEGIN GET DIAGNOSTICS n = NUMBER, rc = ROW_COUNT; GET DIAGNOSTICS CONDITION 1 e = MYSQL_ERRNO, s = RETURNED_SQLSTATE, m = MESSAGE_TEXT; END; INSERT INTO sp_t VALUES (1, 'a'); INSERT INTO sp_t VALUES (1, 'a'); SELECT n, rc, e, s, m; END
CALL sp_x()
-- differential
-- end

-- case: get_stacked_diagnostics
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE e INT; DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN SELECT 1; GET STACKED DIAGNOSTICS CONDITION 1 e = MYSQL_ERRNO; SELECT e; END; SELECT * FROM sp_missing; END
CALL sp_x()
-- differential
-- end

-- case: get_stacked_diagnostics_outside_handler
-- setup: CREATE PROCEDURE sp_x() BEGIN GET STACKED DIAGNOSTICS @n = NUMBER; END
CALL sp_x()
-- differential
-- end

-- case: variable_shadows_column
-- setup: CREATE TABLE sp_t (a INT PRIMARY KEY, b VARCHAR(3))
-- setup: INSERT INTO sp_t VALUES (1, 'x')
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE a INT DEFAULT 7; SELECT a FROM sp_t; SELECT sp_t.a FROM sp_t; END
CALL sp_x()
-- differential
-- end

-- case: variable_scopes_nest
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE v INT DEFAULT 1; BEGIN DECLARE v INT DEFAULT 2; SET v = v + 10; SELECT v; END; SELECT v; END
CALL sp_x()
-- differential
-- end

-- case: variable_default_reads_earlier
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE a INT DEFAULT 2; DECLARE b INT DEFAULT a * 5; SELECT a, b; END
CALL sp_x()
-- differential
-- end

-- case: variable_assignment_out_of_range
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE v TINYINT; SET v = 300; END
CALL sp_x()
-- differential
-- end

-- case: variable_assignment_too_long
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE v VARCHAR(2); SET v = 'abc'; END
CALL sp_x()
-- differential
-- end

-- case: variable_in_limit
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE n INT DEFAULT 2; SELECT id FROM teams ORDER BY id LIMIT n; END
CALL sp_x()
-- differential
-- end

-- case: variable_in_dml
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE v INT DEFAULT 2; UPDATE teams SET name = CONCAT(name, v) WHERE id = v; DELETE FROM people WHERE team_id = v; SELECT COUNT(*) FROM people; END
CALL sp_x()
-- differential
-- end

-- case: parameter_conversion
-- setup: CREATE PROCEDURE sp_x(x INT, y DECIMAL(5,2)) BEGIN SELECT x, y; END
CALL sp_x('12', 3.14159)
-- differential
-- end

-- case: parameter_invalid_number
-- setup: CREATE PROCEDURE sp_x(x INT) BEGIN SELECT x; END
CALL sp_x('abc')
-- differential
-- end

-- case: parameter_count_too_few
-- setup: CREATE PROCEDURE sp_x(x INT) BEGIN SELECT x; END
CALL sp_x()
-- differential
-- end

-- case: out_parameter_starts_null
-- setup: SET @v = 1
-- setup: CREATE PROCEDURE sp_x(OUT x INT) BEGIN SELECT x; SET x = 5; END
CALL sp_x(@v)
-- differential
-- end

-- case: out_parameter_needs_variable
-- setup: CREATE PROCEDURE sp_x(OUT x INT) BEGIN SET x = 5; END
CALL sp_x(1)
-- differential
-- end

-- case: out_parameters_unset_after_failure
-- setup: SET @v = 1
-- setup: CREATE PROCEDURE sp_x(OUT x INT) BEGIN SET x = 5; SIGNAL SQLSTATE '45000'; END
CALL sp_x(@v)
-- differential
-- end

-- case: out_parameter_value
-- setup: CREATE PROCEDURE sp_x(OUT x INT, INOUT y VARCHAR(5)) BEGIN SET x = 5; SET y = CONCAT(y, 'z'); END
-- setup: SET @p = 'ab'
-- setup: CALL sp_x(@v, @p)
SELECT @v, @p
-- differential
-- end

-- case: case_without_match
-- setup: CREATE PROCEDURE sp_x() BEGIN CASE 5 WHEN 1 THEN SELECT 1; END CASE; END
CALL sp_x()
-- differential
-- end

-- case: case_searched_and_simple
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE v INT DEFAULT 3; CASE WHEN v > 5 THEN SELECT 'big'; WHEN v > 2 THEN SELECT 'mid'; ELSE SELECT 'small'; END CASE; CASE v WHEN 3 THEN SELECT 'three'; ELSE SELECT 'other'; END CASE; END
CALL sp_x()
-- differential
-- end

-- case: leave_outer_block
-- setup: CREATE PROCEDURE sp_x() BEGIN outer_b: BEGIN SELECT 1; BEGIN LEAVE outer_b; END; SELECT 'unreached'; END; SELECT 2; END
CALL sp_x()
-- differential
-- end

-- case: loops_nested_labels
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE i, j, n INT DEFAULT 0; o: LOOP SET i = i + 1; SET j = 0; r: REPEAT SET j = j + 1; IF j = 2 THEN ITERATE o; END IF; IF i = 4 THEN LEAVE o; END IF; SET n = n + 1; UNTIL j > 3 END REPEAT; END LOOP; SELECT i, j, n; END
CALL sp_x()
-- differential
-- end

-- case: cursor_two_open_with_join_rows
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE done INT DEFAULT 0; DECLARE i INT; DECLARE s VARCHAR(50); DECLARE all_s TEXT DEFAULT ''; DECLARE c CURSOR FOR SELECT id, name FROM teams ORDER BY id; DECLARE CONTINUE HANDLER FOR NOT FOUND SET done = 1; OPEN c; f: LOOP FETCH c INTO i, s; IF done THEN LEAVE f; END IF; SET all_s = CONCAT(all_s, i, s, ';'); END LOOP; CLOSE c; SELECT all_s; END
CALL sp_x()
-- differential
-- end

-- case: cursor_fetch_past_end_unhandled
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE i INT; DECLARE c CURSOR FOR SELECT 1; OPEN c; FETCH c INTO i; FETCH c INTO i; END
CALL sp_x()
-- differential
-- end

-- case: cursor_not_open
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE i INT; DECLARE c CURSOR FOR SELECT 1; FETCH c INTO i; END
CALL sp_x()
-- differential
-- end

-- case: cursor_open_twice
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE c CURSOR FOR SELECT 1; OPEN c; OPEN c; END
CALL sp_x()
-- differential
-- end

-- case: cursor_fetch_arity
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE i INT; DECLARE c CURSOR FOR SELECT 1, 2; OPEN c; FETCH c INTO i; END
CALL sp_x()
-- differential
-- end

-- case: cursor_reads_state_at_open
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE i INT; DECLARE c CURSOR FOR SELECT COUNT(*) FROM teams; OPEN c; DELETE FROM people; DELETE FROM teams; FETCH c INTO i; SELECT i; END
CALL sp_x()
-- differential
-- end

-- case: select_into_too_many_rows
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE i INT; SELECT id INTO i FROM teams; END
CALL sp_x()
-- differential
-- end

-- case: row_count_between_statements
-- setup: CREATE PROCEDURE sp_x() BEGIN UPDATE teams SET name = 'z' WHERE id < 3; SELECT ROW_COUNT(); SELECT ROW_COUNT(); END
CALL sp_x()
-- differential
-- end

-- case: affected_rows_of_last_statement
-- setup: CREATE PROCEDURE sp_x() BEGIN DELETE FROM people WHERE id = 1; UPDATE teams SET name = 'q'; END
CALL sp_x()
-- differential
-- end

-- case: recursion_refused
-- setup: CREATE PROCEDURE sp_x(n INT) BEGIN IF n > 0 THEN CALL sp_x(n - 1); END IF; END
CALL sp_x(1)
-- differential
-- end

-- case: recursion_allowed
-- setup: SET max_sp_recursion_depth = 5
-- setup: CREATE PROCEDURE sp_x(n INT) BEGIN SELECT n; IF n > 0 THEN CALL sp_x(n - 1); END IF; END
CALL sp_x(2)
-- differential
-- end

-- case: nested_call_out_into_local
-- setup: CREATE PROCEDURE sp_in(v INT, OUT r INT) BEGIN SET r = v * 2; END
-- setup: CREATE PROCEDURE sp_x() BEGIN DECLARE q INT; CALL sp_in(21, q); SELECT q; END
CALL sp_x()
-- differential
-- end

-- case: failure_keeps_earlier_autocommitted_work
-- setup: CREATE PROCEDURE sp_x() BEGIN INSERT INTO teams VALUES (70, 'kept'); INSERT INTO teams VALUES (1, 'dup'); END
CALL sp_x()
-- differential
-- end

-- case: transaction_inside_procedure
-- setup: CREATE PROCEDURE sp_x() BEGIN START TRANSACTION; INSERT INTO teams VALUES (71, 'gone'); ROLLBACK; START TRANSACTION; INSERT INTO teams VALUES (72, 'kept'); COMMIT; END
-- setup: CALL sp_x()
SELECT id FROM teams ORDER BY id
-- differential
-- end

-- case: execute_using
-- setup: SET @s = 'SELECT ? + ?, ?'
-- setup: PREPARE st FROM @s
-- setup: SET @a = 1, @b = 2, @c = 'x'
EXECUTE st USING @a, @b, @c
-- differential
-- end

-- case: create_leave_unknown_label
CREATE PROCEDURE sp_bad() BEGIN LEAVE nope; END
-- differential
-- end

-- case: create_iterate_block_label
CREATE PROCEDURE sp_bad() a: BEGIN ITERATE a; END
-- differential
-- end

-- case: create_duplicate_variable
CREATE PROCEDURE sp_bad() BEGIN DECLARE a INT; DECLARE a INT; END
-- differential
-- end

-- case: create_variable_after_cursor
CREATE PROCEDURE sp_bad() BEGIN DECLARE c CURSOR FOR SELECT 1; DECLARE a INT; END
-- differential
-- end

-- case: create_cursor_after_handler
CREATE PROCEDURE sp_bad() BEGIN DECLARE EXIT HANDLER FOR NOT FOUND BEGIN END; DECLARE c CURSOR FOR SELECT 1; END
-- differential
-- end

-- case: create_undefined_cursor
CREATE PROCEDURE sp_bad() BEGIN OPEN nope; END
-- differential
-- end

-- case: create_undefined_condition
CREATE PROCEDURE sp_bad() BEGIN DECLARE EXIT HANDLER FOR nope BEGIN END; END
-- differential
-- end

-- case: create_duplicate_handler
CREATE PROCEDURE sp_bad() BEGIN DECLARE EXIT HANDLER FOR 1051, 1051 BEGIN END; END
-- differential
-- end

-- case: create_bad_sqlstate
CREATE PROCEDURE sp_bad() BEGIN DECLARE EXIT HANDLER FOR SQLSTATE '00000' BEGIN END; END
-- differential
-- end

-- case: create_return_in_procedure
CREATE PROCEDURE sp_bad() BEGIN RETURN 1; END
-- differential
-- end

-- case: create_end_label_mismatch
CREATE PROCEDURE sp_bad() a: BEGIN END b
-- differential
-- end

-- case: create_label_redefined
CREATE PROCEDURE sp_bad() a: BEGIN a: BEGIN END; END
-- differential
-- end

-- case: create_use_refused
CREATE PROCEDURE sp_bad() BEGIN USE mysql; END
-- differential
-- end

-- case: create_create_procedure_inside
CREATE PROCEDURE sp_bad() BEGIN CREATE PROCEDURE q() SELECT 1; END
-- differential
-- end

-- case: create_placeholder_refused
CREATE PROCEDURE sp_bad() BEGIN SELECT ?; END
-- differential
-- end

-- case: create_select_into_undeclared
CREATE PROCEDURE sp_bad() BEGIN SELECT 1 INTO nope; END
-- differential
-- end

-- case: create_set_undeclared
CREATE PROCEDURE sp_bad() BEGIN SET nope = 1; END
-- differential
-- end

-- case: create_function_without_return
CREATE FUNCTION sf_bad() RETURNS INT DETERMINISTIC BEGIN DECLARE a INT; END
-- differential
-- end

-- case: create_function_not_deterministic
CREATE FUNCTION sf_bad() RETURNS INT RETURN 1
-- differential
-- end

-- case: create_function_with_result_set
CREATE FUNCTION sf_bad() RETURNS INT DETERMINISTIC BEGIN SELECT 1; RETURN 1; END
-- differential
-- end

-- case: create_function_with_commit
CREATE FUNCTION sf_bad() RETURNS INT DETERMINISTIC BEGIN COMMIT; RETURN 1; END
-- differential
-- end

-- case: create_function_with_dynamic_sql
CREATE FUNCTION sf_bad() RETURNS INT DETERMINISTIC BEGIN PREPARE s FROM 'SELECT 1'; RETURN 1; END
-- differential
-- end

-- case: create_function_with_out_parameter
CREATE FUNCTION sf_bad(OUT a INT) RETURNS INT DETERMINISTIC RETURN 1
-- differential
-- end

-- case: function_loop
-- setup: CREATE FUNCTION sf_x(n INT) RETURNS INT DETERMINISTIC BEGIN DECLARE r INT DEFAULT 1; WHILE n > 1 DO SET r = r * n; SET n = n - 1; END WHILE; RETURN r; END
SELECT sf_x(5), sf_x(0)
-- differential
-- end

-- case: function_null_argument
-- setup: CREATE FUNCTION sf_x(a INT) RETURNS INT DETERMINISTIC RETURN a + 1
SELECT sf_x(NULL) IS NULL
-- differential
-- end

-- case: function_ends_without_return
-- setup: CREATE FUNCTION sf_x() RETURNS INT DETERMINISTIC BEGIN IF 1 = 0 THEN RETURN 1; END IF; END
SELECT sf_x()
-- differential
-- end

-- case: function_recursion
-- setup: CREATE FUNCTION sf_x(n INT) RETURNS INT DETERMINISTIC BEGIN IF n > 0 THEN RETURN sf_x(n - 1); END IF; RETURN 0; END
SELECT sf_x(1)
-- differential
-- end

-- case: function_return_too_long
-- setup: CREATE FUNCTION sf_x() RETURNS VARCHAR(2) DETERMINISTIC RETURN 'abc'
SELECT sf_x()
-- differential
-- end

-- case: function_wrong_arity
-- setup: CREATE FUNCTION sf_x(a INT) RETURNS INT DETERMINISTIC RETURN a
SELECT sf_x(1, 2)
-- differential
-- end

-- case: function_in_where
-- setup: CREATE FUNCTION sf_x(a INT) RETURNS INT DETERMINISTIC RETURN a * 2
SELECT id FROM teams WHERE sf_x(id) > 2 ORDER BY id
-- differential
-- end

-- case: function_handler
-- setup: CREATE FUNCTION sf_x(a INT) RETURNS VARCHAR(20) DETERMINISTIC BEGIN DECLARE v VARCHAR(50); DECLARE EXIT HANDLER FOR NOT FOUND RETURN 'none'; SELECT name INTO v FROM teams WHERE id = a; RETURN v; END
SELECT sf_x(1), sf_x(999)
-- differential
-- end

-- case: function_sets_user_variable
-- setup: CREATE FUNCTION sf_x() RETURNS INT DETERMINISTIC BEGIN SET @sf = 5; RETURN 1; END
SELECT sf_x()
-- differential
-- end

-- case: function_writes_row
-- setup: CREATE FUNCTION sf_w() RETURNS INT DETERMINISTIC BEGIN INSERT INTO teams VALUES (80, 'w'); RETURN 1; END
SELECT sf_w()
-- differential
-- end

-- case: drop_procedure_if_exists_missing
DROP PROCEDURE IF EXISTS nope
-- differential
-- end

-- case: create_procedure_exists
-- setup: CREATE PROCEDURE sp_x() SELECT 1
CREATE PROCEDURE SP_X() SELECT 2
-- differential
-- end

-- case: create_procedure_if_not_exists
-- setup: CREATE PROCEDURE sp_x() SELECT 1
-- setup: CREATE PROCEDURE IF NOT EXISTS sp_x() SELECT 2
CALL sp_x()
-- differential
-- end

-- case: client_signal
SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'top'
-- differential
-- end

-- case: client_signal_errno_zero
SIGNAL SQLSTATE '45000' SET MYSQL_ERRNO = 0
-- differential
-- end

-- case: client_execute_unknown
EXECUTE nope
-- differential
-- end

-- case: client_deallocate_unknown
DEALLOCATE PREPARE nope
-- differential
-- end

-- case: client_prepare_two_statements
PREPARE st FROM 'SELECT 1; SELECT 2'
-- differential
-- end

-- case: client_prepare_prepare
PREPARE st FROM 'DEALLOCATE PREPARE x'
-- differential
-- end

-- case: client_prepare_missing_table
PREPARE st FROM 'SELECT * FROM nope'
-- differential
-- end

-- case: client_select_into_undeclared
SELECT 1 INTO nope
-- differential
-- end

-- case: client_execute_arity
-- setup: PREPARE st FROM 'SELECT ?'
EXECUTE st
-- differential
-- end

-- case: client_select_into
-- setup: SELECT id, name INTO @i, @n FROM teams WHERE id = 2
SELECT @i, @n
-- differential
-- end

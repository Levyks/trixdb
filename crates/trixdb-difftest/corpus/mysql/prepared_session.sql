# MySQL 8.4 corpus: SQL-level prepared statements, session variables and DO/USE forms.

-- case: sql_prepare_execute_using_user_variable
-- setup: PREPARE stmt_add FROM 'SELECT ? + 1'
-- setup: SET @a = 5
-- setup: EXECUTE stmt_add USING @a
-- setup: DEALLOCATE PREPARE stmt_add
SELECT 1
-- differential
-- end

-- case: sql_prepare_bad_sql
PREPARE stmt_bad FROM 'SELEC 1'
-- differential
-- end

-- case: sql_deallocate_missing
DEALLOCATE PREPARE no_such_stmt
-- differential
-- end

-- case: sql_execute_undefined_variable
-- setup: PREPARE stmt_null FROM 'SELECT ?'
EXECUTE stmt_null USING @missing_var
-- differential
-- end

-- case: do_statement_expression
DO 1 + 1
-- differential
-- end

-- case: set_user_variable_multiple_assignments
-- setup: SET @a = 1, @b = 2
SELECT @a, @b
-- differential
-- end

-- case: set_user_variable_expression_chain
-- setup: SET @a = 2, @b = @a * 3
SELECT @a, @b
-- differential
-- end

-- case: set_system_variable_unknown_name
SET @@no_such_system_variable = 1
-- differential
-- end

-- case: set_system_variable_readonly_rejected
SET @@version = 'x'
-- differential
-- end

-- case: set_system_variable_global_autocommit_read
SELECT @@global.autocommit, @@session.autocommit
-- differential
-- end

-- case: set_variable_expression_evaluation
-- setup: SET @x = 2 + 3 * 4
SELECT @x
-- differential
-- end

-- case: set_variable_null_assignment
-- setup: SET @x = NULL
SELECT @x IS NULL
-- differential
-- end

-- case: set_variable_same_name_case_insensitive
-- setup: SET @MixedCase = 7
SELECT @mixedcase, @MIXEDCASE
-- differential
-- end

-- case: user_variable_typed_value_roundtrip
-- setup: SET @d = '2024-03-05'
SELECT @d, @d + INTERVAL 1 DAY
-- differential
-- end

-- case: use_extra_database_then_select
-- setup: CREATE DATABASE IF NOT EXISTS extra
-- setup: USE extra
SELECT DATABASE()
-- differential
-- end

-- case: use_information_schema
-- setup: USE information_schema
SELECT DATABASE()
-- differential
-- end

-- case: session_reset_not_mysql_statement
RESET CONNECTION
-- differential
-- end

-- case: change_user_sql_form
CHANGE USER 'nobody' IDENTIFIED BY 'pw'
-- differential
-- end

-- case: create_role_mysql_syntax
CREATE ROLE 'trixdb_corpus_role'
-- differential
-- end

-- case: show_warnings_after_unknown_table
-- setup?: SELECT * FROM no_such_md_table
SELECT 1
-- differential
-- end

-- case: prepared_statement_reuse_after_mode_change
-- setup: SET SESSION sql_mode = 'ANSI_QUOTES'
-- setup: CREATE TABLE psc (x INT)
-- setup: INSERT INTO psc VALUES (3)
SELECT "x" FROM psc
-- differential
-- end

-- case: user_variable_scope_is_session
-- setup: SET @session_only = 11
SELECT @session_only
-- differential
-- end

-- case: merge_statement_not_mysql_syntax
MERGE INTO teams t USING (SELECT 1 AS id) s ON (t.id = s.id) WHEN MATCHED THEN UPDATE SET t.name = 'x'
-- differential
-- end

-- case: kill_unknown_connection_id
KILL 999999
-- differential
-- end

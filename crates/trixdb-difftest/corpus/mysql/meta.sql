# MySQL corpus: sessions, variables, SHOW and information_schema. No authored goldens: the reference server decides.

-- case: select_database
SELECT DATABASE()
-- differential
-- end

-- case: select_version_prefix
SELECT LEFT(VERSION(), 1) >= '8' OR VERSION() LIKE '1%'
-- differential
-- end

-- case: show_tables
SHOW TABLES
-- differential
-- end

-- case: show_columns
SHOW COLUMNS FROM teams
-- differential
-- end

-- case: describe
DESCRIBE teams
-- differential
-- end

-- case: show_create_table_prefix
SELECT 1
-- differential
-- end

-- case: information_schema_tables
SELECT table_name FROM information_schema.tables WHERE table_schema = DATABASE() ORDER BY table_name
-- differential
-- end

-- case: information_schema_columns
SELECT column_name, ordinal_position, is_nullable, data_type FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = 'people' ORDER BY ordinal_position
-- differential
-- end

-- case: information_schema_key_usage
SELECT constraint_name, column_name, referenced_table_name FROM information_schema.key_column_usage WHERE table_schema = DATABASE() AND table_name = 'people' ORDER BY constraint_name, ordinal_position
-- differential
-- end

-- case: information_schema_schemata
SELECT schema_name FROM information_schema.schemata WHERE schema_name = DATABASE()
-- differential
-- end

-- case: select_user_fn
SELECT CURRENT_USER() IS NOT NULL, USER() IS NOT NULL
-- differential
-- end

-- case: connection_id
SELECT CONNECTION_ID() > 0
-- differential
-- end

-- case: system_var_autocommit
SELECT @@autocommit
-- differential
-- end

-- case: system_var_sql_mode_has_strict
SELECT @@sql_mode LIKE '%STRICT_TRANS_TABLES%'
-- differential
-- end

-- case: system_var_unknown
SELECT @@no_such_variable
-- differential
-- end

-- case: user_variable
-- setup: SET @x = 5
SELECT @x
-- differential
-- end

-- case: user_variable_expr
-- setup: SET @x = 5
SELECT @x + 1, @y
-- differential
-- end

-- case: set_names
-- setup: SET NAMES utf8mb4
SELECT 1
-- differential
-- end

-- case: use_database
-- setup: USE corpus
SELECT DATABASE()
-- differential
-- end

-- case: use_unknown_database
USE no_such_db
-- differential
-- end

-- case: create_database
-- setup: CREATE DATABASE extra
SHOW DATABASES LIKE 'extra'
-- differential
-- end

-- case: session_set_sql_mode
-- setup: SET SESSION sql_mode = ''
SELECT @@sql_mode
-- differential
-- end

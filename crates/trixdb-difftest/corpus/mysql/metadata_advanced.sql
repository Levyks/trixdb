# MySQL 8.4 corpus: SHOW forms, information_schema columns, visible schemas and EXPLAIN.

-- case: show_full_tables
SHOW FULL TABLES
-- differential
-- end

-- case: show_tables_like
SHOW TABLES LIKE 'pe%'
-- differential
-- end

-- case: show_tables_where
SHOW TABLES WHERE Tables_in_corpus = 'people'
-- differential
-- end

-- case: show_columns_like
SHOW COLUMNS FROM people LIKE 'n%'
-- differential
-- end

-- case: show_full_columns
SHOW FULL COLUMNS FROM people
-- differential
-- end

-- case: describe_table
DESCRIBE people
-- differential
-- end

-- case: explain_table_alias
EXPLAIN people
-- differential
-- end

-- case: show_index
-- setup: CREATE TABLE md_idx (id INT PRIMARY KEY, v INT, KEY k (v))
SHOW INDEX FROM md_idx
-- differential
-- end

-- case: show_create_database
SHOW CREATE DATABASE corpus
-- differential
-- end

-- case: show_create_view
-- setup: CREATE VIEW md_v AS SELECT id, name FROM teams WHERE id > 1
SHOW CREATE VIEW md_v
-- differential
-- end

-- case: show_warnings_after_cast_warning
-- setup: SELECT CAST('abc' AS SIGNED)
SHOW WARNINGS
-- differential
-- end

-- case: show_warnings_limit
-- setup: SELECT CAST('abc' AS SIGNED)
SHOW WARNINGS LIMIT 1
-- differential
-- end

-- case: show_errors_after_error
-- setup?: SELECT * FROM no_such_table_md
SHOW ERRORS
-- differential
-- end

-- case: show_variables_like_version
SHOW VARIABLES LIKE 'version'
-- differential
-- end

-- case: show_status_like_uptime
SHOW STATUS LIKE 'Uptime'
-- expect-regex: (?m)^Uptime \| \d+$
-- end

-- case: show_grants_current_user
SHOW GRANTS
-- differential
-- end

-- case: show_character_set_like
SHOW CHARACTER SET LIKE 'utf8mb4'
-- differential
-- end

-- case: show_collation_like
SHOW COLLATION LIKE 'utf8mb4_0900_ai_ci'
-- differential
-- end

-- case: show_engines
SHOW ENGINES
-- differential
-- end

-- case: show_table_status
-- clock: 11
SHOW TABLE STATUS LIKE 'teams'
-- differential
-- end

-- case: show_procedure_status_any
-- setup: CREATE PROCEDURE p_any() SELECT 1
SHOW PROCEDURE STATUS WHERE Db = DATABASE()
-- differential
-- end

-- case: information_schema_tables_engine_rows
-- clock: 2
SELECT ENGINE, TABLE_ROWS, CREATE_TIME FROM information_schema.tables WHERE table_schema = DATABASE() AND table_name = 'teams'
-- differential
-- end

-- case: information_schema_columns_default_extra
SELECT COLUMN_NAME, COLUMN_DEFAULT, COLUMN_TYPE, EXTRA FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = 'people' ORDER BY ordinal_position
-- differential
-- end

-- case: information_schema_statistics_columns
SELECT INDEX_NAME, COLUMN_NAME, NON_UNIQUE, COLLATION, INDEX_TYPE FROM information_schema.statistics WHERE table_schema = DATABASE() AND table_name = 'people' ORDER BY INDEX_NAME, SEQ_IN_INDEX
-- differential
-- end

-- case: information_schema_table_constraints
SELECT CONSTRAINT_NAME, CONSTRAINT_TYPE FROM information_schema.table_constraints WHERE table_schema = DATABASE() AND table_name = 'people' ORDER BY CONSTRAINT_NAME
-- differential
-- end

-- case: information_schema_key_column_usage_fk
SELECT CONSTRAINT_NAME, COLUMN_NAME, REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME FROM information_schema.key_column_usage WHERE table_schema = DATABASE() AND table_name = 'people' ORDER BY CONSTRAINT_NAME, ORDINAL_POSITION
-- differential
-- end

-- case: information_schema_views_columns
-- setup: CREATE VIEW md_vi AS SELECT id, name FROM teams WHERE id > 1
SELECT TABLE_NAME, VIEW_DEFINITION, CHECK_OPTION, IS_UPDATABLE FROM information_schema.views WHERE table_schema = DATABASE() AND table_name = 'md_vi'
-- differential
-- end

-- case: information_schema_schemata_defaults
SELECT SCHEMA_NAME, DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME, SQL_PATH FROM information_schema.schemata WHERE schema_name = DATABASE()
-- differential
-- end

-- case: information_schema_tables_approximate_rows
-- setup: CREATE TABLE md_empty (a INT)
SELECT TABLE_NAME, TABLE_TYPE, ENGINE FROM information_schema.tables WHERE table_schema = DATABASE() AND table_name = 'md_empty'
-- differential
-- end

-- case: performance_schema_setup_actors
SELECT COUNT(*) FROM performance_schema.setup_actors
-- differential
-- end

-- case: sys_schema_version
SELECT COUNT(*) FROM sys.version
-- differential
-- end

-- case: explain_select_text
EXPLAIN SELECT * FROM people WHERE id = 1
-- differential
-- end

-- case: explain_select_json
EXPLAIN FORMAT=JSON SELECT * FROM people WHERE id = 1
-- differential
-- end

-- case: explain_analyze_select
EXPLAIN ANALYZE SELECT COUNT(*) FROM people
-- differential
-- end

-- case: explain_update
EXPLAIN UPDATE people SET name = 'X' WHERE id = 1
-- differential
-- end

-- case: analyze_table_basic
-- setup: CREATE TABLE md_an (a INT)
ANALYZE TABLE md_an
-- differential
-- end

-- case: optimize_table_basic
-- setup: CREATE TABLE md_opt (a INT)
OPTIMIZE TABLE md_opt
-- differential
-- end

-- case: check_table_basic
-- setup: CREATE TABLE md_chk (a INT)
CHECK TABLE md_chk
-- differential
-- end

-- case: repair_table_basic
-- setup: CREATE TABLE md_rep (a INT)
REPAIR TABLE md_rep
-- differential
-- end

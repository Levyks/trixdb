# MySQL 8.4 corpus: SQL modes, strictness and mode interactions.

-- case: ansi_quotes_default_double_quoted_string
SELECT "x"
-- differential
-- end

-- case: ansi_quotes_enabled_double_quoted_identifier_errors
-- setup: SET SESSION sql_mode = 'ANSI_QUOTES'
SELECT "x"
-- differential
-- end

-- case: ansi_quotes_enabled_resolves_column
-- setup: SET SESSION sql_mode = 'ANSI_QUOTES'
-- setup: CREATE TABLE aq (x INT)
-- setup: INSERT INTO aq VALUES (7)
SELECT "x" FROM aq
-- differential
-- end

-- case: no_backslash_escapes_literal_length
-- setup: SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'
SELECT 'a\nb', LENGTH('a\nb'), HEX('a\nb')
-- differential
-- end

-- case: backslash_escapes_default_literal_length
SELECT LENGTH('a\nb'), HEX('a\nb')
-- differential
-- end

-- case: no_backslash_escapes_invalid_quote_escape
-- setup: SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'
SELECT 'it\'s'
-- differential
-- end

-- case: pipes_as_concat_default_or
SELECT 'a' || 'b', 0 || 1
-- differential
-- end

-- case: pipes_as_concat_enabled_concat
-- setup: SET SESSION sql_mode = 'PIPES_AS_CONCAT'
SELECT 'a' || 'b', CONCAT('a', 'b'), '1' || '2'
-- differential
-- end

-- case: high_not_precedence_default
SELECT NOT 0 = 2, NOT 1 = 1
-- differential
-- end

-- case: high_not_precedence_enabled
-- setup: SET SESSION sql_mode = 'HIGH_NOT_PRECEDENCE'
SELECT NOT 0 = 2, NOT 1 = 1
-- differential
-- end

-- case: ignore_space_default_function_call
SELECT ABS (-1), COUNT (*) FROM teams
-- differential
-- end

-- case: ignore_space_enabled_function_call
-- setup: SET SESSION sql_mode = 'IGNORE_SPACE'
SELECT ABS (-1), COUNT (*) FROM teams
-- differential
-- end

-- case: only_full_group_by_default_rejects
-- setup: CREATE TABLE ofg (k INT, v INT)
-- setup: INSERT INTO ofg VALUES (1, 10), (2, 20)
SELECT k, v FROM ofg GROUP BY k ORDER BY k
-- differential
-- end

-- case: only_full_group_by_disabled
-- setup: SET SESSION sql_mode = ''
-- setup: CREATE TABLE ofg (k INT, v INT)
-- setup: INSERT INTO ofg VALUES (1, 10), (2, 20)
SELECT k, v FROM ofg GROUP BY k ORDER BY k
-- differential
-- end

-- case: strict_mode_varchar_truncation_enabled
-- setup: CREATE TABLE sm (v VARCHAR(3))
INSERT INTO sm VALUES ('abcd')
-- differential
-- end

-- case: strict_mode_varchar_truncation_disabled
-- setup: SET SESSION sql_mode = ''
-- setup: CREATE TABLE sm (v VARCHAR(3))
INSERT INTO sm VALUES ('abcd')
-- differential
-- end

-- case: strict_mode_tinyint_range_enabled
-- setup: CREATE TABLE sir (i TINYINT)
INSERT INTO sir VALUES (300)
-- differential
-- end

-- case: strict_mode_tinyint_range_disabled
-- setup: SET SESSION sql_mode = ''
-- setup: CREATE TABLE sir (i TINYINT)
INSERT INTO sir VALUES (300)
-- differential
-- end

-- case: no_zero_date_disabled_accepts_zero
-- setup: SET SESSION sql_mode = ''
-- setup: CREATE TABLE zd (v DATE)
INSERT INTO zd VALUES ('0000-00-00')
-- differential
-- end

-- case: no_zero_date_default_rejects_zero
-- setup: CREATE TABLE zd (v DATE)
INSERT INTO zd VALUES ('0000-00-00')
-- differential
-- end

-- case: no_zero_in_date_disabled_accepts_partial
-- setup: SET SESSION sql_mode = ''
-- setup: CREATE TABLE zid (v DATE)
INSERT INTO zid VALUES ('2024-00-10')
-- differential
-- end

-- case: no_zero_in_date_default_rejects_partial
-- setup: CREATE TABLE zid (v DATE)
INSERT INTO zid VALUES ('2024-00-10')
-- differential
-- end

-- case: division_by_zero_select_default
SELECT 1 / 0
-- differential
-- end

-- case: division_by_zero_select_disabled
-- setup: SET SESSION sql_mode = ''
SELECT 1 / 0
-- differential
-- end

-- case: division_by_zero_insert_enabled
-- setup: CREATE TABLE dz (x DOUBLE)
INSERT INTO dz VALUES (1 / 0)
-- differential
-- end

-- case: division_by_zero_insert_disabled
-- setup: SET SESSION sql_mode = ''
-- setup: CREATE TABLE dz (x DOUBLE)
INSERT INTO dz VALUES (1 / 0)
-- differential
-- end

-- case: no_unsigned_subtraction_default
SELECT CAST(1 AS UNSIGNED) - 2
-- differential
-- end

-- case: no_unsigned_subtraction_enabled
-- setup: SET SESSION sql_mode = 'NO_UNSIGNED_SUBTRACTION'
SELECT CAST(1 AS UNSIGNED) - 2
-- differential
-- end

-- case: no_auto_value_on_zero_default
-- setup: CREATE TABLE az (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(5))
-- setup: INSERT INTO az VALUES (0, 'a')
SELECT id, v FROM az ORDER BY id
-- differential
-- end

-- case: no_auto_value_on_zero_enabled
-- setup: SET SESSION sql_mode = 'NO_AUTO_VALUE_ON_ZERO'
-- setup: CREATE TABLE az (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(5))
-- setup: INSERT INTO az VALUES (0, 'a')
SELECT id, v FROM az ORDER BY id
-- differential
-- end

-- case: invalid_sql_mode_rejected
SET SESSION sql_mode = 'NOT_A_REAL_MODE'
-- differential
-- end

-- case: sql_mode_readback_composite
-- setup: SET SESSION sql_mode = 'ANSI_QUOTES,PIPES_AS_CONCAT'
SELECT @@sql_mode
-- differential
-- end

-- case: sql_mode_empty_readback
-- setup: SET SESSION sql_mode = ''
SELECT @@sql_mode
-- differential
-- end

-- case: mode_change_does_not_rewrite_stored_default
-- setup: SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'
-- setup: CREATE TABLE md (s VARCHAR(20) DEFAULT 'a\nb')
-- setup: SET SESSION sql_mode = ''
-- setup: INSERT INTO md VALUES (DEFAULT)
SELECT LENGTH(s), HEX(s) FROM md
-- differential
-- end

-- case: mode_change_restores_default_quotes
-- setup: SET SESSION sql_mode = 'ANSI_QUOTES'
-- setup: CREATE TABLE aq2 (x INT)
-- setup: INSERT INTO aq2 VALUES (7)
-- setup: SET SESSION sql_mode = ''
SELECT "x" FROM aq2
-- differential
-- end

-- case: sql_mode_combined_ansi_no_backslash
-- setup: SET SESSION sql_mode = 'ANSI_QUOTES,NO_BACKSLASH_ESCAPES'
-- setup: CREATE TABLE cb (x INT)
-- setup: INSERT INTO cb VALUES (4)
SELECT "x" FROM cb
-- differential
-- end

-- case: sql_mode_invalid_keeps_previous_assignment
-- setup: SET SESSION sql_mode = ''
-- setup?: SET SESSION sql_mode = 'NOT_A_REAL_MODE'
SELECT @@sql_mode
-- differential
-- end

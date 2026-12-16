# MySQL 8.4 corpus: character sets, SET NAMES/CHARACTER SET and introducers.

-- case: default_charset_variables
SELECT @@character_set_client, @@character_set_connection, @@character_set_results, @@character_set_server, @@character_set_database
-- differential
-- end

-- case: default_collation_variables
SELECT @@collation_connection, @@collation_server, @@collation_database
-- differential
-- end

-- case: set_names_utf8mb4_vars
-- setup: SET NAMES utf8mb4
SELECT @@character_set_client, @@character_set_connection, @@character_set_results, @@collation_connection
-- differential
-- end

-- case: set_names_latin1_vars
-- setup: SET NAMES latin1
SELECT @@character_set_client, @@character_set_connection, @@character_set_results, @@collation_connection
-- differential
-- end

-- case: set_names_latin1_collate_vars
-- setup: SET NAMES latin1 COLLATE latin1_swedish_ci
SELECT @@character_set_client, @@character_set_connection, @@character_set_results, @@collation_connection
-- differential
-- end

-- case: set_names_utf8mb4_0900_as_cs_vars
-- setup: SET NAMES utf8mb4 COLLATE utf8mb4_0900_as_cs
SELECT @@character_set_client, @@character_set_connection, @@collation_connection
-- differential
-- end

-- case: set_names_binary_vars
-- setup: SET NAMES binary
SELECT @@character_set_client, @@character_set_connection, @@collation_connection
-- differential
-- end

-- case: set_names_default_resets
-- setup: SET NAMES latin1
-- setup: SET NAMES DEFAULT
SELECT @@character_set_client, @@character_set_connection, @@collation_connection
-- differential
-- end

-- case: set_character_set_latin1_vars
-- setup: SET CHARACTER SET latin1
SELECT @@character_set_client, @@character_set_connection, @@character_set_results, @@collation_connection
-- differential
-- end

-- case: set_character_set_default_resets
-- setup: SET CHARACTER SET latin1
-- setup: SET CHARACTER SET DEFAULT
SELECT @@character_set_client, @@character_set_connection, @@character_set_results, @@collation_connection
-- differential
-- end

-- case: set_names_invalid_charset
SET NAMES no_such_charset
-- differential
-- end

-- case: set_names_invalid_collation
SET NAMES utf8mb4 COLLATE no_such_collation
-- differential
-- end

-- case: set_names_utf8_alias
-- setup: SET NAMES utf8
SELECT @@character_set_client, @@character_set_connection, @@collation_connection
-- differential
-- end

-- case: set_names_utf8mb3_alias
-- setup: SET NAMES utf8mb3
SELECT @@character_set_client, @@character_set_connection, @@collation_connection
-- differential
-- end

-- case: set_collation_connection_variable
-- setup: SET collation_connection = 'utf8mb4_0900_as_cs'
SELECT @@collation_connection
-- differential
-- end

-- case: introducer_utf8mb4_literal
SELECT _utf8mb4'hello', LENGTH(_utf8mb4'hello'), CHAR_LENGTH(_utf8mb4'hello')
-- differential
-- end

-- case: introducer_utf8mb4_multibyte
SELECT _utf8mb4'héllo', LENGTH(_utf8mb4'héllo'), CHAR_LENGTH(_utf8mb4'héllo')
-- differential
-- end

-- case: introducer_latin1_hex_bytes
SELECT HEX(_latin1 X'E9'), CHAR_LENGTH(_latin1 X'E9')
-- differential
-- end

-- case: introducer_binary_hex_bytes
SELECT HEX(_binary X'00FF'), LENGTH(_binary X'00FF')
-- differential
-- end

-- case: charset_convert_latin1_to_utf8mb4
SELECT HEX(CONVERT(_latin1 X'E9' USING utf8mb4)), CHAR_LENGTH(CONVERT(_latin1 X'E9' USING utf8mb4))
-- differential
-- end

-- case: charset_convert_utf8mb4_to_latin1
SELECT HEX(CONVERT(_utf8mb4'é' USING latin1)), CHAR_LENGTH(CONVERT(_utf8mb4'é' USING latin1))
-- differential
-- end

-- case: charset_incompatible_introducer_collation
SELECT _utf8mb4'a' COLLATE latin1_swedish_ci
-- differential
-- end

-- case: charset_null_and_literal_metadata
SELECT NULL AS n, _utf8mb4'abc' AS s
-- differential
-- end

-- case: table_charset_default_information_schema
-- setup: CREATE TABLE cs_tbl (s VARCHAR(10)) DEFAULT CHARSET=latin1 COLLATE=latin1_swedish_ci
SELECT CHARACTER_SET_NAME, COLLATION_NAME FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = 'cs_tbl' AND column_name = 's'
-- differential
-- end

-- case: column_charset_collation_information_schema
-- setup: CREATE TABLE cs_col (s VARCHAR(10) CHARACTER SET latin1 COLLATE latin1_bin)
SELECT CHARACTER_SET_NAME, COLLATION_NAME FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = 'cs_col' AND column_name = 's'
-- differential
-- end

-- case: set_names_then_literal
-- setup: SET NAMES utf8mb4
SELECT 'héllo', LENGTH('héllo'), CHAR_LENGTH('héllo')
-- differential
-- end

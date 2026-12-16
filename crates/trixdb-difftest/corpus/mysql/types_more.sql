# MySQL 8.4 corpus: additional type domains, boundaries and multi-row conversion behavior.

-- case: bit_type_roundtrip
-- setup: CREATE TABLE tm_bit (b BIT(8))
-- setup: INSERT INTO tm_bit VALUES (b'10101010')
SELECT b + 0, HEX(b), LENGTH(b) FROM tm_bit
-- differential
-- end

-- case: bit_type_default_length
-- setup: CREATE TABLE tm_bit2 (b BIT)
-- setup: INSERT INTO tm_bit2 VALUES (1)
SELECT b + 0 FROM tm_bit2
-- differential
-- end

-- case: set_type_roundtrip
-- setup: CREATE TABLE tm_set (s SET('a','b','c'))
-- setup: INSERT INTO tm_set VALUES ('a,c')
SELECT s, s + 0 FROM tm_set
-- differential
-- end

-- case: set_type_invalid_member
-- setup: CREATE TABLE tm_set2 (s SET('a','b','c'))
INSERT INTO tm_set2 VALUES ('d')
-- differential
-- end

-- case: enum_ordinal_and_name
-- setup: CREATE TABLE tm_enum (e ENUM('x','y','z'))
-- setup: INSERT INTO tm_enum VALUES ('y'), (3)
SELECT e, e + 0 FROM tm_enum ORDER BY e + 0
-- differential
-- end

-- case: enum_case_insensitive_value
-- setup: CREATE TABLE tm_enum2 (e ENUM('x','y'))
-- setup: INSERT INTO tm_enum2 VALUES ('Y')
SELECT e, e + 0 FROM tm_enum2
-- differential
-- end

-- case: binary_padding_zero_bytes
-- setup: CREATE TABLE tm_bin (b BINARY(4))
-- setup: INSERT INTO tm_bin VALUES ('ab')
SELECT HEX(b), LENGTH(b) FROM tm_bin
-- differential
-- end

-- case: varbinary_embedded_bytes
-- setup: CREATE TABLE tm_varbin (b VARBINARY(10))
-- setup: INSERT INTO tm_varbin VALUES (X'00FF41')
SELECT HEX(b), LENGTH(b) FROM tm_varbin
-- differential
-- end

-- case: char_trailing_spaces_retrieval
-- setup: CREATE TABLE tm_char (c CHAR(5))
-- setup: INSERT INTO tm_char VALUES ('ab   ')
SELECT c, LENGTH(c), c = 'ab' FROM tm_char
-- differential
-- end

-- case: varchar_embedded_nul
-- setup: CREATE TABLE tm_nul (v VARCHAR(10))
-- setup: INSERT INTO tm_nul VALUES (_binary X'610062')
SELECT HEX(v), LENGTH(v), CHAR_LENGTH(v) FROM tm_nul
-- differential
-- end

-- case: lob_family_roundtrip
-- setup: CREATE TABLE tm_lob (tt TINYTEXT, mt MEDIUMTEXT, tb TINYBLOB, lb LONGBLOB)
-- setup: INSERT INTO tm_lob VALUES ('a', 'bb', X'00', X'FF00FF')
SELECT tt, mt, HEX(tb), HEX(lb), LENGTH(tt), LENGTH(tb), LENGTH(lb) FROM tm_lob
-- differential
-- end

-- case: text_invalid_utf8_rejected
-- setup: CREATE TABLE tm_badutf (v VARCHAR(10))
INSERT INTO tm_badutf VALUES (_binary X'FF')
-- differential
-- end

-- case: year_type_values
-- setup: CREATE TABLE tm_year (y YEAR)
-- setup: INSERT INTO tm_year VALUES (2024), (0), (99)
SELECT y FROM tm_year ORDER BY y
-- differential
-- end

-- case: year_out_of_range
-- setup: CREATE TABLE tm_year2 (y YEAR)
INSERT INTO tm_year2 VALUES (2156)
-- differential
-- end

-- case: decimal_rounding_half
-- setup: CREATE TABLE tm_dec (d DECIMAL(5,2))
-- setup: INSERT INTO tm_dec VALUES (1.005), (2.345), (-1.005)
SELECT d FROM tm_dec ORDER BY d
-- differential
-- end

-- case: decimal_invalid_scale_ddl
CREATE TABLE tm_dec_bad (d DECIMAL(5,6))
-- differential
-- end

-- case: unsigned_extrema_and_overflow
-- setup: CREATE TABLE tm_uns (a TINYINT UNSIGNED, b BIGINT UNSIGNED)
-- setup: INSERT INTO tm_uns VALUES (255, 18446744073709551615)
SELECT a, b FROM tm_uns
-- differential
-- end

-- case: insert_ignore_clamps_range
-- setup: CREATE TABLE tm_ign (a INT PRIMARY KEY, v TINYINT)
-- setup: INSERT INTO tm_ign VALUES (1, 1)
INSERT IGNORE INTO tm_ign VALUES (2, 300), (3, 3)
-- differential
-- end

-- case: multi_row_insert_partial_error_atomic
-- setup: CREATE TABLE tm_atomic (a INT PRIMARY KEY, v TINYINT)
INSERT INTO tm_atomic VALUES (1, 1), (2, 300), (3, 3)
-- differential
-- end

-- case: multi_row_insert_ignore_keeps_valid
-- setup: CREATE TABLE tm_atomic2 (a INT PRIMARY KEY, v TINYINT)
INSERT IGNORE INTO tm_atomic2 VALUES (1, 1), (2, 300), (3, 3)
-- differential
-- end

-- case: decimal_scale_descriptor
-- setup: CREATE TABLE tm_dec2 (d DECIMAL(10,4))
-- setup: INSERT INTO tm_dec2 VALUES (12.34)
SELECT d FROM tm_dec2
-- differential
-- end

-- case: boolean_column_type_metadata
-- setup: CREATE TABLE tm_bool (b BOOLEAN)
SELECT COLUMN_TYPE, DATA_TYPE FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = 'tm_bool' AND column_name = 'b'
-- differential
-- end

-- case: enum_empty_member
-- setup: CREATE TABLE tm_enum3 (e ENUM('', 'a'))
-- setup: INSERT INTO tm_enum3 VALUES ('')
SELECT e, e + 0 FROM tm_enum3
-- differential
-- end

-- case: uuid_column_type_rejected
CREATE TABLE tm_uuid (u UUID)
-- differential
-- end

-- case: floating_exponent_literal
SELECT 1.5e2, 1e-3, 2.5e+1
-- differential
-- end

-- case: implicit_string_conversion_arithmetic
SELECT '12abc' + 1, 'abc' + 1, ' 5 ' + 1
-- differential
-- end

-- case: shift_and_bitwise_operations
SELECT 1 << 63, 18446744073709551615 >> 60, BIT_COUNT(255), ~0
-- differential
-- end

-- case: division_modulo_edges
SELECT MOD(-5, 3), -5 % 3, 5 DIV 2, -5 DIV 2, 5 DIV -2
-- differential
-- end

# MySQL 8.4 corpus: lexical forms, identifiers, literals, comments, markers and comments.

-- case: backtick_doubled_identifier
-- setup: CREATE TABLE `a``b` (x INT)
-- setup: INSERT INTO `a``b` VALUES (3)
SELECT x FROM `a``b`
-- differential
-- end

-- case: backtick_reserved_words
-- setup: CREATE TABLE `select` (`from` INT, `where` INT)
-- setup: INSERT INTO `select` VALUES (1, 2)
SELECT `from`, `where` FROM `select`
-- differential
-- end

-- case: hex_literals_and_bit_literals
SELECT X'4142', 0x4142, b'1010', 0b1010, HEX(X'4142')
-- differential
-- end

-- case: charset_introducers
SELECT _utf8mb4'abc', _utf8mb4 X'4142' AS h
-- differential
-- end

-- case: escaped_nul_and_backslash
SELECT LENGTH('a\0b'), HEX('a\0b'), 'a\\b'
-- differential
-- end

-- case: doubled_quote_strings
SELECT 'it''s', "dq"
-- differential
-- end

-- case: executable_version_comment
SELECT /*!80000 1 + 1 */, 2
-- differential
-- end

-- case: optimizer_hint_comment
SELECT /*+ MAX_EXECUTION_TIME(1000) */ COUNT(*) FROM teams
-- differential
-- end

-- case: hash_comment_trailing
SELECT 1 # trailing comment
-- differential
-- end

-- case: dash_comment_requires_whitespace
SELECT 1--2
-- differential
-- end

-- case: comment_markers_inside_strings
SELECT '-- not comment', '/*not*/', '#not'
-- differential
-- end

-- case: semicolon_inside_string
SELECT 'a;b', LENGTH('a;b')
-- differential
-- end

-- case: unicode_identifier_backtick
-- setup: CREATE TABLE `café` (x INT)
-- setup: INSERT INTO `café` VALUES (9)
SELECT x FROM `café`
-- differential
-- end

-- case: unicode_literal_lengths
SELECT LENGTH('é€🚀'), CHAR_LENGTH('é€🚀')
-- differential
-- end

-- case: bit_literal_odd_bits_length
SELECT LENGTH(b'0'), LENGTH(b'101010101'), b'1010' + 0
-- differential
-- end

-- case: question_mark_in_strings_not_bind_marker
SELECT '?' AS lit, ? AS bound
-- bind: int 7
-- differential
-- end

-- case: question_mark_in_comment_not_bind_marker
SELECT 1 /* ? */ # ?
-- differential
-- end

-- case: dollar_and_hash_in_identifiers
-- setup: CREATE TABLE t$1 (a$b INT)
-- setup: INSERT INTO t$1 VALUES (5)
SELECT a$b FROM t$1
-- differential
-- end

-- case: at_variables_lexing_unset
SELECT @x, @y IS NULL, @@autocommit
-- differential
-- end

-- case: multi_line_statement_with_comments
SELECT
  1 AS a, /* middle */
  2 AS b -- trailing
-- differential
-- end

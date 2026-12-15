# MySQL corpus: scalar functions. No authored goldens: the reference server decides.

-- case: abs_sign
SELECT ABS(-3), SIGN(-3), SIGN(0), SIGN(5)
-- differential
-- end

-- case: round_trunc
SELECT ROUND(2.5), ROUND(-2.5), ROUND(1.2345, 2), TRUNCATE(1.999, 1)
-- differential
-- end

-- case: ceil_floor
SELECT CEIL(1.2), FLOOR(1.8), CEILING(-1.2), FLOOR(-1.2)
-- differential
-- end

-- case: mod_power
SELECT MOD(10, 3), POW(2, 10), POWER(2, 0.5), SQRT(16)
-- differential
-- end

-- case: greatest_least
SELECT GREATEST(1, 5, 3), LEAST(4, 2, 9)
-- differential
-- end

-- case: concat
SELECT CONCAT('a', 'b', 'c'), CONCAT('a', NULL), CONCAT_WS('-', 'a', NULL, 'c')
-- differential
-- end

-- case: length_char_length
SELECT LENGTH('héllo'), CHAR_LENGTH('héllo')
-- differential
-- end

-- case: upper_lower
SELECT UPPER('abc'), LOWER('ABC'), UCASE('x'), LCASE('Y')
-- differential
-- end

-- case: substr
SELECT SUBSTRING('abcdef', 2, 3), SUBSTR('abcdef', -2), SUBSTRING('abcdef' FROM 3)
-- differential
-- end

-- case: left_right
SELECT LEFT('abcdef', 2), RIGHT('abcdef', 2)
-- differential
-- end

-- case: trim
SELECT TRIM('  x  '), LTRIM('  x'), RTRIM('x  '), TRIM(BOTH 'x' FROM 'xxaxx'), TRIM(LEADING 'x' FROM 'xxa')
-- differential
-- end

-- case: pad
SELECT LPAD('7', 3, '0'), RPAD('7', 3, '*'), LPAD('abcdef', 3, '0')
-- differential
-- end

-- case: replace_instr
SELECT REPLACE('a-b-c', '-', '+'), INSTR('hello', 'l'), LOCATE('l', 'hello', 4), POSITION('e' IN 'hello')
-- differential
-- end

-- case: reverse_repeat
SELECT REVERSE('abc'), REPEAT('ab', 3), SPACE(3), LENGTH(SPACE(3))
-- differential
-- end

-- case: ascii_char
SELECT ASCII('A'), CHAR(72, 105), ORD('a')
-- differential
-- end

-- case: format_hex
SELECT HEX(255), HEX('ab'), UNHEX('6162'), BIN(5), OCT(8), CONV('ff', 16, 10)
-- differential
-- end

-- case: coalesce_ifnull
SELECT COALESCE(NULL, NULL, 3), IFNULL(NULL, 'x'), IFNULL(1, 2), NULLIF(1, 1), NULLIF(1, 2)
-- differential
-- end

-- case: if_function
SELECT IF(1 < 2, 'y', 'n'), IF(NULL, 'y', 'n'), IF(0, 'y', 'n')
-- differential
-- end

-- case: elt_field
SELECT ELT(2, 'a', 'b', 'c'), FIELD('b', 'a', 'b', 'c'), FIND_IN_SET('b', 'a,b,c')
-- differential
-- end

-- case: cast_signed
SELECT CAST('12abc' AS SIGNED), CAST('3.7' AS SIGNED), CAST(3.7 AS SIGNED)
-- differential
-- end

-- case: cast_char_decimal
SELECT CAST(12 AS CHAR), CAST('3.14159' AS DECIMAL(10, 2)), CAST(5 AS DECIMAL(4, 1))
-- differential
-- end

-- case: cast_date
SELECT CAST('2024-03-05' AS DATE), CAST('2024-03-05 10:20:30' AS DATETIME)
-- differential
-- end

-- case: convert_fn
SELECT CONVERT('5', SIGNED), CONVERT(7, CHAR)
-- differential
-- end

-- case: implicit_string_to_number
SELECT '3' + 4, '3abc' + 4, 3 + '0.5'
-- differential
-- end

-- case: division_by_zero
SELECT 1 / 0
-- differential
-- end

-- case: integer_division_zero
SELECT 5 DIV 0
-- differential
-- end

-- case: mod_zero
SELECT 5 % 0
-- differential
-- end

-- case: bit_ops
SELECT 5 & 3, 5 | 3, 5 ^ 3, ~0 & 255, 1 << 4, 256 >> 2, BIT_COUNT(7)
-- differential
-- end

-- case: logical_ops
SELECT 1 AND 0, 1 OR 0, NOT 1, 1 XOR 1, NULL AND 0, NULL OR 1
-- differential
-- end

-- case: comparison_types
SELECT 1 = 1.0, '1' = 1, 'a' = 'A', 'a' = 'a '
-- differential
-- end

-- case: math_funcs
SELECT EXP(0), LN(1), LOG(100) > 4, LOG10(1000), LOG2(8)
-- differential
-- end

-- case: trig
SELECT ROUND(SIN(0), 3), ROUND(COS(0), 3), ROUND(PI(), 5), ROUND(ATAN2(1, 1), 4)
-- differential
-- end

-- case: md5_sha
SELECT MD5('a'), SHA1('a'), SHA2('a', 256)
-- differential
-- end

-- case: lpad_null
SELECT LPAD(NULL, 3, 'x')
-- differential
-- end

-- case: insert_fn
SELECT INSERT('abcdef', 2, 3, 'XY'), SUBSTRING_INDEX('a.b.c', '.', 2), SUBSTRING_INDEX('a.b.c', '.', -1)
-- differential
-- end

-- case: strcmp
SELECT STRCMP('a', 'b'), STRCMP('b', 'a'), STRCMP('a', 'a')
-- differential
-- end

-- case: quote_fn
SELECT QUOTE('it''s'), QUOTE(NULL)
-- differential
-- end

-- case: is_true
SELECT 1 IS TRUE, 0 IS FALSE, NULL IS UNKNOWN, 2 IS NOT TRUE
-- differential
-- end

-- case: interval_fn
SELECT `INTERVAL`(5, 1, 3, 7)
-- differential
-- end

-- case: regexp
SELECT 'abc' REGEXP '^a', 'abc' RLIKE 'b$', REGEXP_LIKE('abc', 'B', 'i'), REGEXP_REPLACE('a1b2', '[0-9]', '#')
-- differential
-- end

-- case: json_extract
SELECT JSON_EXTRACT('{\"a\": [1, 2]}', '$.a[1]'), JSON_UNQUOTE(JSON_EXTRACT('{\"k\": \"v\"}', '$.k'))
-- differential
-- end

-- case: json_object_array
SELECT JSON_OBJECT('a', 1, 'b', 'x'), JSON_ARRAY(1, 'two', NULL)
-- differential
-- end

-- case: json_valid_type
SELECT JSON_VALID('{\"a\":1}'), JSON_VALID('nope'), JSON_TYPE('[1]')
-- differential
-- end

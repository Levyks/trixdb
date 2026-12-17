-- Implicit conversion and the scalar builtins. The reference decides every
-- case.

-- case: number_column_compared_with_text
-- setup: CREATE TABLE cv_n (n NUMBER)
-- setup: INSERT INTO cv_n VALUES (10)
SELECT n FROM cv_n WHERE n = '10.0'
-- differential
-- end

-- case: text_column_compared_with_number
-- setup: CREATE TABLE cv_t (t VARCHAR2(5))
-- setup: INSERT INTO cv_t VALUES ('010')
SELECT t FROM cv_t WHERE t = 10
-- differential
-- end

-- case: text_column_that_is_no_number
-- setup: CREATE TABLE cv_x (t VARCHAR2(5))
-- setup: INSERT INTO cv_x VALUES ('abc')
SELECT t FROM cv_x WHERE t = 10
-- differential
-- end

-- case: date_column_compared_with_text
-- setup: CREATE TABLE cv_d (d DATE)
-- setup: INSERT INTO cv_d VALUES (DATE '2024-02-29')
SELECT d FROM cv_d WHERE d = '2024-02-29 00:00:00'
-- differential
-- end

-- case: date_compared_with_number
SELECT 1 FROM DUAL WHERE SYSDATE = 1
-- differential
-- end

-- case: char_column_compared_with_a_shorter_literal
-- setup: CREATE TABLE cv_c (c CHAR(5) PRIMARY KEY)
-- setup: INSERT INTO cv_c VALUES ('ab')
SELECT c FROM cv_c WHERE c = 'ab'
-- differential
-- end

-- case: char_column_in_a_list
-- setup: CREATE TABLE cv_ci (c CHAR(5))
-- setup: INSERT INTO cv_ci VALUES ('ab')
SELECT c FROM cv_ci WHERE c IN ('x', 'ab ')
-- differential
-- end

-- case: text_in_arithmetic
SELECT '5' + 1, '5' * '2' FROM DUAL
-- differential
-- end

-- case: text_in_arithmetic_is_no_number
SELECT 'a' + 1 FROM DUAL
-- differential
-- end

-- case: date_concatenated_with_text
SELECT DATE '2024-01-31' || 'a' FROM DUAL
-- differential
-- end

-- case: number_concatenated_with_text
SELECT 'x' || 0.5 || -0.5 FROM DUAL
-- differential
-- end

-- case: nvl_converts_to_its_first_argument
SELECT NVL(1, '2'), NVL('a', 2) FROM DUAL
-- differential
-- end

-- case: coalesce_mixes_no_types
SELECT COALESCE(1, '2') FROM DUAL
-- differential
-- end

-- case: case_mixes_no_types
SELECT CASE WHEN 1 = 1 THEN 1 ELSE 'a' END FROM DUAL
-- differential
-- end

-- case: decode_converts_to_its_first_result
SELECT DECODE(1, 1, 'a', 2), DECODE(1, '1', 5, '6') FROM DUAL
-- differential
-- end

-- case: greatest_converts_to_its_first_argument
SELECT GREATEST(1, '2'), LEAST('10', 9) FROM DUAL
-- differential
-- end

-- case: function_converts_its_argument
SELECT UPPER(123), LENGTH(12345), SUBSTR(98765, 2, 2) FROM DUAL
-- differential
-- end

-- case: date_plus_days_stays_a_date
SELECT TIMESTAMP '2024-02-29 10:00:00.5' + 1 FROM DUAL
-- differential
-- end

-- case: timestamp_column_shows_its_own_precision
-- setup: CREATE TABLE cv_ts (a TIMESTAMP(3), b TIMESTAMP)
-- setup: INSERT INTO cv_ts VALUES (TIMESTAMP '2024-02-29 10:00:00.5', TIMESTAMP '2024-02-29 10:00:00.5')
SELECT TO_CHAR(a), TO_CHAR(b) FROM cv_ts
-- differential
-- end

-- case: interval_scaled_by_a_number
SELECT TO_CHAR(INTERVAL '1' DAY * 1.5), TO_CHAR(INTERVAL '1-6' YEAR TO MONTH * 2) FROM DUAL
-- differential
-- end

-- case: intervals_of_two_kinds
SELECT INTERVAL '1' DAY - INTERVAL '1' MONTH FROM DUAL
-- differential
-- end

-- case: power_and_square_root_are_exact_numbers
SELECT POWER(3, 50), SQRT(16), POWER(2, -1) FROM DUAL
-- differential
-- end

-- case: logarithm_of_zero
SELECT LN(0) FROM DUAL
-- differential
-- end

-- case: too_few_optional_arguments
SELECT INSTR('a') FROM DUAL
-- differential
-- end

-- case: too_many_optional_arguments
SELECT TO_CHAR(1, '9', 'NLS_CURRENCY=x', 4) FROM DUAL
-- differential
-- end

-- case: wrong_count_of_fixed_arguments
SELECT MOD(1) FROM DUAL
-- differential
-- end

-- case: back_reference_in_a_pattern
SELECT REGEXP_SUBSTR('abcabc', '(abc)\1'), REGEXP_REPLACE('John Smith', '(.*) (.*)', '\2, \1') FROM DUAL
-- differential
-- end

-- case: format_model_of_a_date
SELECT TO_CHAR(DATE '2024-02-29', 'FMDDth "of" Month, YYYY'), TO_CHAR(DATE '2024-02-29', 'Ddspth') FROM DUAL
-- differential
-- end

-- case: language_of_a_format_model
SELECT TO_CHAR(DATE '2024-02-01', 'Day Month', 'NLS_DATE_LANGUAGE=FRENCH') FROM DUAL
-- differential
-- end

-- case: numeric_characters_of_the_session
-- setup: ALTER SESSION SET NLS_NUMERIC_CHARACTERS = ',.'
SELECT TO_CHAR(1234.5), TO_CHAR(1234.5, '9G999D9'), TO_NUMBER('1,5') + 1 FROM DUAL
-- differential
-- end

-- case: null_model
SELECT NVL(TO_CHAR(5, NULL), 'null'), NVL(TO_CHAR(TO_NUMBER('5', NULL)), 'null') FROM DUAL
-- differential
-- end

-- case: ranking_fraction_is_an_exact_number
SELECT CUME_DIST() OVER (ORDER BY id), RATIO_TO_REPORT(id) OVER () FROM people ORDER BY id
-- differential
-- end

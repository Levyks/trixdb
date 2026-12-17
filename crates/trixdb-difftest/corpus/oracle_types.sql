-- Declared types: what the dictionary and the descriptor say, what a column
-- accepts, and the digits a number keeps. The reference decides every case.

-- case: dictionary_describes_each_declared_type
-- setup: CREATE TABLE ty_all (a CHAR(5), b VARCHAR2(5), b2 VARCHAR2(5 CHAR), c NCHAR(3), d NVARCHAR2(3), e RAW(4), f BINARY_FLOAT, g BINARY_DOUBLE, h FLOAT, i FLOAT(10), j NUMBER(5,2), j2 NUMBER(10), j3 NUMBER, j4 NUMBER(*,2), l CLOB, m BLOB, n NCLOB, o DATE, p TIMESTAMP(3), q TIMESTAMP WITH TIME ZONE, r TIMESTAMP WITH LOCAL TIME ZONE, s INTERVAL YEAR TO MONTH, t INTERVAL DAY(3) TO SECOND(2), w REAL, x DOUBLE PRECISION, y INTEGER)
SELECT column_name, data_type, data_length, data_precision, data_scale, char_length, char_used FROM user_tab_columns WHERE table_name = 'TY_ALL' ORDER BY column_id
-- differential
-- end

-- case: character_columns_describe_their_own_type
-- setup: CREATE TABLE ty_chr (a CHAR(5), b VARCHAR2(5), c NCHAR(3), d NVARCHAR2(3))
-- setup: INSERT INTO ty_chr VALUES ('ab', 'ab', 'ab', 'ab')
SELECT a, b, c, d FROM ty_chr
-- differential
-- end

-- case: national_text_keeps_every_character
-- setup: CREATE TABLE ty_nat (c NCHAR(3), d NVARCHAR2(5), e VARCHAR2(20))
-- setup: INSERT INTO ty_nat VALUES (N'é', N'añ€日', 'añ€日')
SELECT c, d, e FROM ty_nat
-- differential
-- end

-- case: national_column_filled_from_plain_text
-- setup: CREATE TABLE ty_nat2 (c NCHAR(3), d NVARCHAR2(5), e VARCHAR2(20))
-- setup: INSERT INTO ty_nat2 VALUES ('é', 'añ€日', 'añ€日')
SELECT c, d, e FROM ty_nat2
-- differential
-- end

-- case: national_lob_keeps_every_character
-- setup: CREATE TABLE ty_nclob (id NUMBER, n NCLOB, l CLOB)
-- setup: INSERT INTO ty_nclob VALUES (1, N'añ€日', 'añ€日')
SELECT n, l FROM ty_nclob
-- differential
-- end

-- case: numeric_columns_describe_their_own_type
-- setup: CREATE TABLE ty_num (f BINARY_FLOAT, g BINARY_DOUBLE, h FLOAT, j NUMBER(5,2), k NUMBER)
-- setup: INSERT INTO ty_num VALUES (1.5, 1.5, 1.5, 1.5, 1.5)
SELECT f, g, h, j, k FROM ty_num
-- differential
-- end

-- case: char_is_stored_blank_padded
-- setup: CREATE TABLE ty_pad (a CHAR(5), b VARCHAR2(5))
-- setup: INSERT INTO ty_pad VALUES ('ab', 'ab')
SELECT LENGTH(a), LENGTH(b) FROM ty_pad
-- differential
-- end

-- case: byte_length_counts_encoded_bytes
-- setup: CREATE TABLE ty_byte (b VARCHAR2(5))
INSERT INTO ty_byte VALUES (UNISTR('\00e9\00e9\00e9'))
-- differential
-- end

-- case: char_length_counts_characters
-- setup: CREATE TABLE ty_char (b VARCHAR2(5 CHAR))
INSERT INTO ty_char VALUES (UNISTR('\00e9\00e9\00e9\00e9\00e9'))
-- differential
-- end

-- case: char_column_too_long
-- setup: CREATE TABLE ty_long (a CHAR(5))
INSERT INTO ty_long VALUES ('abcdef')
-- differential
-- end

-- case: raw_column_too_long
-- setup: CREATE TABLE ty_raw (e RAW(4))
INSERT INTO ty_raw VALUES (HEXTORAW('0102030405'))
-- differential
-- end

-- case: float_precision_counts_binary_digits
-- setup: CREATE TABLE ty_flt (i FLOAT(10), w FLOAT(1))
-- setup: INSERT INTO ty_flt VALUES (123.456, 123.456)
SELECT i, w FROM ty_flt
-- differential
-- end

-- case: float_precision_out_of_range
SELECT CAST(1 AS FLOAT(127)) FROM DUAL
-- differential
-- end

-- case: number_scale_rounds_on_assignment
-- setup: CREATE TABLE ty_scale (j NUMBER(5,2), k NUMBER(3,-2))
-- setup: INSERT INTO ty_scale VALUES (1.555, 12350)
SELECT j, k FROM ty_scale
-- differential
-- end

-- case: number_precision_exceeded
-- setup: CREATE TABLE ty_prec (j NUMBER(5,2))
INSERT INTO ty_prec VALUES (1234.5)
-- differential
-- end

-- case: quotient_keeps_forty_digits
SELECT 1/3, 2/3 FROM DUAL
-- differential
-- end

-- case: quotient_with_odd_leading_pair_keeps_thirty_nine
SELECT 10/3, 20/3 FROM DUAL
-- differential
-- end

-- case: product_rounds_at_the_last_kept_digit
SELECT 12345678901234567890 * 12345678901234567891 FROM DUAL
-- differential
-- end

-- case: long_literal_is_rounded
SELECT 1234567890123456789012345678901234567890 FROM DUAL
-- differential
-- end

-- case: long_literal_in_a_comparison
SELECT 'equal' FROM DUAL WHERE 1.0000000000000000000000000000000000000000000001 = 1
-- differential
-- end

-- case: thirty_nine_digit_literal_is_exact
SELECT 'equal' FROM DUAL WHERE 1.00000000000000000000000000000000000001 = 1
-- differential
-- end

-- case: forty_digit_values_survive_an_index
-- setup: CREATE TABLE ty_idx (k NUMBER CONSTRAINT ty_idx_pk PRIMARY KEY, v NUMBER)
-- setup: INSERT INTO ty_idx VALUES (1/3, 1)
-- setup: INSERT INTO ty_idx VALUES (2/3, 2)
SELECT v FROM ty_idx WHERE k = 2/3
-- differential
-- end

-- case: key_column_is_mandatory_without_a_constraint_of_its_own
-- setup: CREATE TABLE ty_nn (a NUMBER PRIMARY KEY, b NUMBER NOT NULL, c NUMBER)
SELECT constraint_type, COUNT(*) FROM user_constraints WHERE table_name = 'TY_NN' GROUP BY constraint_type ORDER BY constraint_type
-- differential
-- end

-- case: dropping_the_key_releases_its_columns
-- setup: CREATE TABLE ty_rel (a NUMBER PRIMARY KEY, b NUMBER NOT NULL)
-- setup: ALTER TABLE ty_rel DROP PRIMARY KEY
SELECT column_name, nullable FROM user_tab_columns WHERE table_name = 'TY_REL' ORDER BY column_id
-- differential
-- end

-- case: dropping_the_key_keeps_a_declared_not_null
-- setup: CREATE TABLE ty_keep (a NUMBER NOT NULL PRIMARY KEY, b NUMBER)
-- setup: ALTER TABLE ty_keep DROP PRIMARY KEY
SELECT column_name, nullable FROM user_tab_columns WHERE table_name = 'TY_KEEP' ORDER BY column_id
-- differential
-- end

-- case: released_key_column_takes_null
-- setup: CREATE TABLE ty_null (a NUMBER PRIMARY KEY, b NUMBER)
-- setup: ALTER TABLE ty_null DROP PRIMARY KEY
INSERT INTO ty_null VALUES (NULL, 1)
-- differential
-- end

-- case: create_table_as_copies_only_a_declared_not_null
-- setup: CREATE TABLE ty_src (a NUMBER PRIMARY KEY, b NUMBER NOT NULL, c NUMBER)
-- setup: CREATE TABLE ty_copy AS SELECT * FROM ty_src
SELECT column_name, nullable FROM user_tab_columns WHERE table_name = 'TY_COPY' ORDER BY column_id
-- differential
-- end

-- case: number_with_star_precision
-- setup: CREATE TABLE ty_star (a NUMBER(*), b NUMBER(*,2), c NUMBER(*,-2))
-- setup: INSERT INTO ty_star VALUES (1.555, 1.555, 12350)
SELECT a, b, c FROM ty_star
-- differential
-- end

-- case: number_precision_declaration_out_of_range
SELECT CAST(1 AS NUMBER(39)) FROM DUAL
-- differential
-- end

-- case: number_scale_declaration_out_of_range
SELECT CAST(1 AS NUMBER(5,128)) FROM DUAL
-- differential
-- end

-- case: timestamp_precision_declaration_out_of_range
SELECT CAST(SYSDATE AS TIMESTAMP(10)) FROM DUAL
-- differential
-- end

-- case: long_raw_column_is_described
-- setup: CREATE TABLE ty_lr (a NUMBER, b LONG RAW)
SELECT column_name, data_type, data_length FROM user_tab_columns WHERE table_name = 'TY_LR' ORDER BY column_id
-- differential
-- end

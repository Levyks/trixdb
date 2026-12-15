# MySQL corpus: column types, defaults and conversions. No authored goldens: the reference server decides.

-- case: int_widths
-- setup: CREATE TABLE ty (a TINYINT, b SMALLINT, c MEDIUMINT, d INT, e BIGINT)
-- setup: INSERT INTO ty VALUES (1, 2, 3, 4, 5)
SELECT * FROM ty
-- differential
-- end

-- case: tinyint_range
-- setup: CREATE TABLE ty (a TINYINT)
-- setup: INSERT INTO ty VALUES (127)
SELECT * FROM ty
-- differential
-- end

-- case: tinyint_overflow
-- setup: CREATE TABLE ty (a TINYINT)
INSERT INTO ty VALUES (128)
-- differential
-- end

-- case: unsigned_negative
-- setup: CREATE TABLE ty (a INT UNSIGNED)
INSERT INTO ty VALUES (-1)
-- differential
-- end

-- case: unsigned_max
-- setup: CREATE TABLE ty (a BIGINT UNSIGNED)
-- setup: INSERT INTO ty VALUES (18446744073709551615)
SELECT * FROM ty
-- differential
-- end

-- case: decimal_scale
-- setup: CREATE TABLE ty (a DECIMAL(5, 2))
-- setup: INSERT INTO ty VALUES (3.14159)
SELECT * FROM ty
-- differential
-- end

-- case: decimal_overflow
-- setup: CREATE TABLE ty (a DECIMAL(3, 1))
INSERT INTO ty VALUES (123.4)
-- differential
-- end

-- case: varchar_too_long
-- setup: CREATE TABLE ty (a VARCHAR(3))
INSERT INTO ty VALUES ('abcd')
-- differential
-- end

-- case: char_padding
-- setup: CREATE TABLE ty (a CHAR(5))
-- setup: INSERT INTO ty VALUES ('ab')
SELECT * FROM ty
-- differential
-- end

-- case: text_roundtrip
-- setup: CREATE TABLE ty (a TEXT)
-- setup: INSERT INTO ty VALUES ('long text')
SELECT * FROM ty
-- differential
-- end

-- case: blob_roundtrip
-- setup: CREATE TABLE ty (a BLOB)
-- setup: INSERT INTO ty VALUES (X'DEADBEEF')
SELECT * FROM ty
-- differential
-- end

-- case: bool_alias
-- setup: CREATE TABLE ty (a BOOLEAN)
-- setup: INSERT INTO ty VALUES (TRUE), (FALSE)
SELECT * FROM ty
-- differential
-- end

-- case: enum_column
-- setup: CREATE TABLE ty (a ENUM('small', 'large'))
-- setup: INSERT INTO ty VALUES ('small')
SELECT * FROM ty
-- differential
-- end

-- case: enum_invalid
-- setup: CREATE TABLE ty (a ENUM('small', 'large'))
INSERT INTO ty VALUES ('huge')
-- differential
-- end

-- case: date_column
-- setup: CREATE TABLE ty (a DATE, b DATETIME, c TIMESTAMP NULL)
-- setup: INSERT INTO ty VALUES ('2024-03-05', '2024-03-05 10:20:30', '2024-03-05 10:20:30')
SELECT * FROM ty
-- differential
-- end

-- case: time_column
-- setup: CREATE TABLE ty (a TIME)
-- setup: INSERT INTO ty VALUES ('10:20:30'), ('-01:00:00')
SELECT * FROM ty
-- differential
-- end

-- case: double_float
-- setup: CREATE TABLE ty (a DOUBLE, b FLOAT)
-- setup: INSERT INTO ty VALUES (1.5, 2.5)
SELECT * FROM ty
-- differential
-- end

-- case: default_values
-- setup: CREATE TABLE ty (a INT DEFAULT 7, b VARCHAR(5) DEFAULT 'x', c INT)
-- setup: INSERT INTO ty (c) VALUES (1)
SELECT * FROM ty
-- differential
-- end

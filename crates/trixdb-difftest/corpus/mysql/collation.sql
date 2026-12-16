# MySQL 8.4 corpus: collation weights, coercibility, mixing and index behavior.

-- case: collation_0900_ai_ci_basics
SELECT 'a' = 'A' COLLATE utf8mb4_0900_ai_ci, 'a' = 'á' COLLATE utf8mb4_0900_ai_ci, 'a' = 'A ' COLLATE utf8mb4_0900_ai_ci
-- differential
-- end

-- case: collation_0900_as_cs_basics
SELECT 'a' = 'A' COLLATE utf8mb4_0900_as_cs, 'a' = 'á' COLLATE utf8mb4_0900_as_cs, 'a' = 'a ' COLLATE utf8mb4_0900_as_cs
-- differential
-- end

-- case: collation_0900_as_ci_basics
SELECT 'a' = 'A' COLLATE utf8mb4_0900_as_ci, 'a' = 'á' COLLATE utf8mb4_0900_as_ci, 'a' = 'a ' COLLATE utf8mb4_0900_as_ci
-- differential
-- end

-- case: collation_0900_bin_basics
SELECT 'a' = 'A' COLLATE utf8mb4_0900_bin, 'a' = 'á' COLLATE utf8mb4_0900_bin, 'a' = 'a ' COLLATE utf8mb4_0900_bin
-- differential
-- end

-- case: collation_general_ci_weights
SELECT 'a' = 'A' COLLATE utf8mb4_general_ci, 'á' = 'a' COLLATE utf8mb4_general_ci, 'ß' = 'ss' COLLATE utf8mb4_general_ci
-- differential
-- end

-- case: collation_unicode_ci_weights
SELECT 'a' = 'A' COLLATE utf8mb4_unicode_ci, 'ß' = 'ss' COLLATE utf8mb4_unicode_ci, 'á' = 'a' COLLATE utf8mb4_unicode_ci
-- differential
-- end

-- case: collation_utf8mb4_bin_padding
SELECT 'a' = 'A' COLLATE utf8mb4_bin, 'a' = 'a ' COLLATE utf8mb4_bin
-- differential
-- end

-- case: binary_collation_bytes
SELECT _binary'a' = _binary'A', _binary'a' = _binary'a'
-- differential
-- end

-- case: trailing_space_padding_modes
SELECT 'a' = 'a ' COLLATE utf8mb4_0900_ai_ci, 'a' = 'a ' COLLATE utf8mb4_0900_as_cs, 'a' = 'a ' COLLATE utf8mb4_general_ci
-- differential
-- end

-- case: accent_case_join_cardinality
-- setup: CREATE TABLE coll_t (id INT PRIMARY KEY, v VARCHAR(20))
-- setup: INSERT INTO coll_t VALUES (1, 'a'), (2, 'A'), (3, 'á')
SELECT COUNT(*) FROM coll_t x JOIN coll_t y ON x.v = y.v COLLATE utf8mb4_0900_ai_ci
-- differential
-- end

-- case: collation_distinct_group_concat
-- setup: CREATE TABLE coll_d (v VARCHAR(20))
-- setup: INSERT INTO coll_d VALUES ('a'), ('A'), ('á')
SELECT COUNT(DISTINCT v), GROUP_CONCAT(v ORDER BY v SEPARATOR ',') FROM coll_d
-- differential
-- end

-- case: collation_like_weights
SELECT 'A' LIKE 'a' COLLATE utf8mb4_0900_ai_ci, 'á' LIKE 'a' COLLATE utf8mb4_0900_ai_ci, 'a ' LIKE 'a' COLLATE utf8mb4_0900_ai_ci
-- differential
-- end

-- case: collation_emoji_and_lengths
SELECT '😀' = '😀' COLLATE utf8mb4_0900_ai_ci, LENGTH('😀'), CHAR_LENGTH('😀')
-- differential
-- end

-- case: collation_composed_decomposed_accent
SELECT 'é' = 'é' COLLATE utf8mb4_0900_ai_ci, LENGTH('é'), LENGTH('é')
-- differential
-- end

-- case: collation_turkish_dotted_i
SELECT 'I' = 'ı' COLLATE utf8mb4_0900_ai_ci, 'i' = 'İ' COLLATE utf8mb4_0900_ai_ci
-- differential
-- end

-- case: collation_sharp_s_expansion
SELECT 'ß' = 'ss' COLLATE utf8mb4_0900_ai_ci, 'ß' = 'SS' COLLATE utf8mb4_0900_as_cs
-- differential
-- end

-- case: collation_explicit_precedence
SELECT 'a' COLLATE utf8mb4_bin = 'A' COLLATE utf8mb4_bin, 'a' COLLATE utf8mb4_0900_ai_ci = 'A' COLLATE utf8mb4_0900_as_cs
-- differential
-- end

-- case: collation_illegal_mix
SELECT 'a' COLLATE utf8mb4_bin = 'a' COLLATE latin1_bin
-- differential
-- end

-- case: collation_invalid_name
SELECT 'a' COLLATE no_such_collation
-- differential
-- end

-- case: unique_index_ai_ci_collision
-- setup: CREATE TABLE cu (v VARCHAR(10) COLLATE utf8mb4_0900_ai_ci UNIQUE)
-- setup: INSERT INTO cu VALUES ('a')
INSERT INTO cu VALUES ('A')
-- differential
-- end

-- case: unique_index_bin_allows_case
-- setup: CREATE TABLE cu2 (v VARCHAR(10) COLLATE utf8mb4_0900_bin UNIQUE)
-- setup: INSERT INTO cu2 VALUES ('a'), ('A')
SELECT COUNT(*), GROUP_CONCAT(v ORDER BY v SEPARATOR ',') FROM cu2
-- differential
-- end

-- case: collation_order_group_concat
-- setup: CREATE TABLE co (v VARCHAR(10))
-- setup: INSERT INTO co VALUES ('a'), ('B'), ('á'), ('A')
SELECT GROUP_CONCAT(v ORDER BY v SEPARATOR ',') FROM co
-- differential
-- end

-- case: collation_prefix_index_lookup
-- setup: CREATE TABLE cp (v VARCHAR(20), KEY idx_prefix (v(3)))
-- setup: INSERT INTO cp VALUES ('abcd'), ('abce')
SELECT COUNT(*) FROM cp WHERE v LIKE 'abc%'
-- differential
-- end

-- case: collation_hash_join
SELECT COUNT(*) FROM (SELECT 'a' COLLATE utf8mb4_0900_ai_ci AS v) x JOIN (SELECT 'A' COLLATE utf8mb4_0900_ai_ci AS v) y ON x.v = y.v
-- differential
-- end

-- case: collation_cast_character_set
SELECT CAST('a' AS CHAR CHARACTER SET utf8mb4) COLLATE utf8mb4_0900_ai_ci = 'A'
-- differential
-- end

-- case: collation_like_escape
SELECT 'a_b' LIKE 'a\_b', 'a%b' LIKE 'a\%b', 'axb' LIKE 'a\_b'
-- differential
-- end

-- case: collation_column_metadata
-- setup: CREATE TABLE cm (v VARCHAR(10) COLLATE utf8mb4_0900_as_cs)
SELECT COLLATION_NAME FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = 'cm' AND column_name = 'v'
-- differential
-- end

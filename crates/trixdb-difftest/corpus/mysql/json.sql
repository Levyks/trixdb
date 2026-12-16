# MySQL 8.4 corpus: native JSON validation, paths, extraction, constructors, mutation and indexing.

-- case: json_valid_and_type
SELECT JSON_VALID('{"a":1}'), JSON_VALID('nope'), JSON_TYPE('[1]'), JSON_TYPE('{"a":null}')
-- differential
-- end

-- case: json_invalid_column_assignment
-- setup: CREATE TABLE jt_bad (doc JSON)
INSERT INTO jt_bad VALUES ('{bad')
-- differential
-- end

-- case: json_duplicate_keys_last_wins
SELECT JSON_EXTRACT('{"a":1,"a":2}', '$.a'), CAST('{"a":1,"a":2}' AS JSON)
-- differential
-- end

-- case: json_object_normalization_order
SELECT CAST('{"b":1,"a":2}' AS JSON)
-- differential
-- end

-- case: json_arrays_and_scalars
SELECT JSON_TYPE('1'), JSON_TYPE('"x"'), JSON_TYPE('true'), JSON_TYPE('null'), JSON_TYPE('[1,2]')
-- differential
-- end

-- case: json_null_missing_sql_null
SELECT JSON_EXTRACT('{"a":null}', '$.a'), JSON_EXTRACT('{}', '$.a'), JSON_EXTRACT(NULL, '$.a'), JSON_TYPE(JSON_EXTRACT('{"a":null}', '$.a'))
-- differential
-- end

-- case: json_unquote_escapes
SELECT JSON_UNQUOTE('"a\nb"'), JSON_UNQUOTE(JSON_EXTRACT('{"k":"a\nb"}', '$.k'))
-- differential
-- end

-- case: json_arrow_operators_table
-- setup: CREATE TABLE jt_ops (id INT PRIMARY KEY, doc JSON)
-- setup: INSERT INTO jt_ops VALUES (1, '{"a":{"b":[1,2]},"s":"x"}')
SELECT doc->'$.a', doc->>'$.s', doc->'$.a.b[1]' FROM jt_ops
-- differential
-- end

-- case: json_extract_multiple_paths
SELECT JSON_EXTRACT('{"a":1,"b":[2,3]}', '$.a', '$.b[1]')
-- differential
-- end

-- case: json_path_wildcards
SELECT JSON_EXTRACT('{"a":1,"b":2}', '$.*'), JSON_EXTRACT('[1,2,3]', '$[*]')
-- differential
-- end

-- case: json_path_missing_returns_null
SELECT JSON_EXTRACT('{"a":1}', '$.b'), JSON_EXTRACT('{"a":1}', '$.b[0]')
-- differential
-- end

-- case: json_path_invalid
SELECT JSON_EXTRACT('{"a":1}', 'bad')
-- differential
-- end

-- case: json_object_array_constructors
SELECT JSON_OBJECT('a', 1, 'b', NULL), JSON_ARRAY(1, 'two', NULL)
-- differential
-- end

-- case: json_object_duplicate_key_constructor
SELECT JSON_OBJECT('a', 1, 'a', 2)
-- differential
-- end

-- case: json_contains
SELECT JSON_CONTAINS('[1,2,3]', '2'), JSON_CONTAINS('{"a":1}', '{"a":1}'), JSON_CONTAINS('[1,2]', '[2]')
-- differential
-- end

-- case: json_contains_path
SELECT JSON_CONTAINS_PATH('{"a":1}', 'one', '$.a', '$.b'), JSON_CONTAINS_PATH('{"a":1}', 'all', '$.a', '$.b')
-- differential
-- end

-- case: json_search
SELECT JSON_SEARCH('["a","b"]', 'one', 'b'), JSON_SEARCH('{"k":"a"}', 'one', 'a')
-- differential
-- end

-- case: json_set_insert_replace_remove
SELECT JSON_SET('{"a":1}', '$.b', 2), JSON_INSERT('{"a":1}', '$.a', 2), JSON_REPLACE('{"a":1}', '$.b', 2), JSON_REMOVE('{"a":1,"b":2}', '$.a')
-- differential
-- end

-- case: json_merge_patch_preserve
SELECT JSON_MERGE_PATCH('{"a":1,"b":2}', '{"a":3,"c":4}'), JSON_MERGE_PRESERVE('[1]', '[2]')
-- differential
-- end

-- case: json_keys_length_depth
SELECT JSON_KEYS('{"a":1,"b":2}'), JSON_LENGTH('[1,2,3]'), JSON_DEPTH('[[1]]')
-- differential
-- end

-- case: json_quote
SELECT JSON_QUOTE('a"b'), JSON_QUOTE('plain')
-- differential
-- end

-- case: json_arrayagg_objectagg
-- setup: CREATE TABLE jt_agg (k VARCHAR(5), v INT)
-- setup: INSERT INTO jt_agg VALUES ('a', 1)
SELECT JSON_ARRAYAGG(v), JSON_OBJECTAGG(k, v) FROM jt_agg
-- differential
-- end

-- case: json_table_basic
SELECT * FROM JSON_TABLE('{"a":[1,2]}', '$' COLUMNS (x INT PATH '$.a[0]')) AS jt
-- differential
-- end

-- case: json_table_error_on_empty
SELECT * FROM JSON_TABLE('{}', '$' COLUMNS (x INT PATH '$.missing' ERROR ON EMPTY)) AS jt
-- differential
-- end

-- case: json_cast_invalid_errors
SELECT CAST('bad' AS JSON)
-- differential
-- end

-- case: json_column_roundtrip
-- setup: CREATE TABLE jt_col (id INT, doc JSON)
-- setup: INSERT INTO jt_col VALUES (1, '{"a":1}')
SELECT doc FROM jt_col
-- differential
-- end

-- case: json_generated_column
-- setup: CREATE TABLE jt_gen (doc JSON, a INT AS (JSON_EXTRACT(doc, '$.a')))
-- setup: INSERT INTO jt_gen (doc) VALUES ('{"a":7}')
SELECT a FROM jt_gen
-- differential
-- end

-- case: json_generated_column_index
-- setup: CREATE TABLE jt_idx (doc JSON, a INT AS (JSON_EXTRACT(doc, '$.a')), KEY ix_a (a))
-- setup: INSERT INTO jt_idx (doc) VALUES ('{"a":7}')
SELECT doc FROM jt_idx WHERE a = 7
-- differential
-- end

-- case: json_arrow_precedence_in_where
-- setup: CREATE TABLE jt_prec (id INT, doc JSON)
-- setup: INSERT INTO jt_prec VALUES (1, '{"a":2}')
SELECT id FROM jt_prec WHERE doc->>'$.a' = 2 AND 1 = doc->'$.a'
-- differential
-- end

-- case: json_valid_on_column
-- setup: CREATE TABLE jt_val (doc JSON)
-- setup: INSERT INTO jt_val VALUES ('{"a":1}')
SELECT JSON_VALID(doc) FROM jt_val
-- differential
-- end

-- case: json_string_input_escaping
SELECT JSON_EXTRACT('{"k":"a\\"b"}', '$.k'), JSON_UNQUOTE(JSON_EXTRACT('{"k":"a\\"b"}', '$.k'))
-- differential
-- end

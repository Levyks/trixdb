# MySQL 8.4 corpus: full-text indexes, MATCH modes and relevance ordering.

-- case: fulltext_natural_language_query
-- setup: CREATE TABLE ft_a (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))
-- setup: INSERT INTO ft_a VALUES (1, 'mysql database engine'), (2, 'oracle database'), (3, 'unrelated text')
SELECT id FROM ft_a WHERE MATCH(body) AGAINST ('database' IN NATURAL LANGUAGE MODE) ORDER BY id
-- differential
-- end

-- case: fulltext_boolean_mode_operators
-- setup: CREATE TABLE ft_b (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))
-- setup: INSERT INTO ft_b VALUES (1, 'mysql database'), (2, 'oracle database'), (3, 'mysql only')
SELECT id FROM ft_b WHERE MATCH(body) AGAINST ('+mysql -oracle' IN BOOLEAN MODE) ORDER BY id
-- differential
-- end

-- case: fulltext_query_expansion
-- setup: CREATE TABLE ft_c (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))
-- setup: INSERT INTO ft_c VALUES (1, 'mysql database'), (2, 'database server')
SELECT id FROM ft_c WHERE MATCH(body) AGAINST ('mysql' WITH QUERY EXPANSION) ORDER BY id
-- differential
-- end

-- case: fulltext_relevance_ordering
-- setup: CREATE TABLE ft_d (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))
-- setup: INSERT INTO ft_d VALUES (1, 'mysql mysql mysql'), (2, 'mysql database')
SELECT id, MATCH(body) AGAINST ('mysql') AS score FROM ft_d WHERE MATCH(body) AGAINST ('mysql') ORDER BY score DESC, id
-- differential
-- end

-- case: fulltext_phrase_search
-- setup: CREATE TABLE ft_e (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))
-- setup: INSERT INTO ft_e VALUES (1, 'mysql database engine'), (2, 'database mysql engine')
SELECT id FROM ft_e WHERE MATCH(body) AGAINST ('"mysql database"' IN BOOLEAN MODE) ORDER BY id
-- differential
-- end

-- case: fulltext_boolean_prefix_wildcard
-- setup: CREATE TABLE ft_f (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))
-- setup: INSERT INTO ft_f VALUES (1, 'database'), (2, 'datastore')
SELECT id FROM ft_f WHERE MATCH(body) AGAINST ('data*' IN BOOLEAN MODE) ORDER BY id
-- differential
-- end

-- case: fulltext_short_token_query
-- setup: CREATE TABLE ft_g (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))
-- setup: INSERT INTO ft_g VALUES (1, 'a the database')
SELECT COUNT(*) FROM ft_g WHERE MATCH(body) AGAINST ('the' IN NATURAL LANGUAGE MODE)
-- differential
-- end

-- case: fulltext_invalid_column_error
SELECT MATCH(name) AGAINST ('Ada') FROM people
-- differential
-- end

-- case: fulltext_created_by_alter_table
-- setup: CREATE TABLE ft_h (id INT PRIMARY KEY, body TEXT)
-- setup: INSERT INTO ft_h VALUES (1, 'mysql database')
-- setup: ALTER TABLE ft_h ADD FULLTEXT KEY ft_body (body)
SELECT id FROM ft_h WHERE MATCH(body) AGAINST ('mysql') ORDER BY id
-- differential
-- end

-- case: fulltext_index_metadata
-- setup: CREATE TABLE ft_i (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))
SELECT INDEX_NAME, INDEX_TYPE FROM information_schema.statistics WHERE table_schema = DATABASE() AND table_name = 'ft_i'
-- differential
-- end

-- case: fulltext_drop_index
-- setup: CREATE TABLE ft_j (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))
-- setup: ALTER TABLE ft_j DROP INDEX ft_body
SELECT COUNT(*) FROM ft_j WHERE MATCH(body) AGAINST ('mysql')
-- differential
-- end

-- case: fulltext_varchar_column
-- setup: CREATE TABLE ft_k (id INT PRIMARY KEY, body VARCHAR(100), FULLTEXT KEY ft_body (body))
-- setup: INSERT INTO ft_k VALUES (1, 'mysql database')
SELECT id FROM ft_k WHERE MATCH(body) AGAINST ('database') ORDER BY id
-- differential
-- end

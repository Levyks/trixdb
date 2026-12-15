# MySQL corpus: basic SELECT. No authored goldens: the reference server decides.

-- case: literal_arithmetic
SELECT 1 + 2 * 3, 10 / 4, 10 DIV 4, 10 % 3, -5 MOD 3
-- differential
-- end

-- case: string_literals
SELECT 'abc', "dq", 'it''s', 'a\\nb'
-- differential
-- end

-- case: where_and_order
SELECT name FROM people WHERE team_id = 1 ORDER BY name DESC
-- differential
-- end

-- case: limit_offset
SELECT id FROM people ORDER BY id LIMIT 2 OFFSET 1
-- differential
-- end

-- case: limit_comma
SELECT id FROM people ORDER BY id LIMIT 1, 2
-- differential
-- end

-- case: distinct
SELECT DISTINCT team_id FROM people ORDER BY team_id
-- differential
-- end

-- case: group_by_having
SELECT team_id, COUNT(*) c FROM people GROUP BY team_id HAVING COUNT(*) > 1
-- differential
-- end

-- case: group_by_null_group
SELECT team_id, COUNT(*) FROM people GROUP BY team_id ORDER BY team_id
-- differential
-- end

-- case: order_by_null_first
SELECT team_id FROM people ORDER BY team_id
-- differential
-- end

-- case: order_by_null_desc
SELECT team_id FROM people ORDER BY team_id DESC
-- differential
-- end

-- case: inner_join
SELECT p.name, t.name FROM people p JOIN teams t ON t.id = p.team_id ORDER BY p.id
-- differential
-- end

-- case: left_join
SELECT p.name, t.name FROM people p LEFT JOIN teams t ON t.id = p.team_id ORDER BY p.id
-- differential
-- end

-- case: right_join
SELECT p.name, t.name FROM people p RIGHT JOIN teams t ON t.id = p.team_id ORDER BY t.id, p.id
-- differential
-- end

-- case: cross_join
SELECT COUNT(*) FROM people CROSS JOIN teams
-- differential
-- end

-- case: join_using
SELECT id, name FROM teams JOIN (SELECT 1 AS id, 'x' AS tag) s USING (id)
-- differential
-- end

-- case: subquery_in
SELECT name FROM people WHERE team_id IN (SELECT id FROM teams WHERE name = 'Engineering') ORDER BY id
-- differential
-- end

-- case: subquery_exists
SELECT name FROM teams t WHERE EXISTS (SELECT 1 FROM people p WHERE p.team_id = t.id) ORDER BY id
-- differential
-- end

-- case: scalar_subquery
SELECT name, (SELECT COUNT(*) FROM people p WHERE p.team_id = t.id) FROM teams t ORDER BY id
-- differential
-- end

-- case: derived_table
SELECT x.n FROM (SELECT name AS n FROM people WHERE id < 3) x ORDER BY x.n
-- differential
-- end

-- case: union_all
SELECT id FROM teams UNION ALL SELECT id FROM people ORDER BY id
-- differential
-- end

-- case: union_distinct
SELECT team_id FROM people UNION SELECT id FROM teams ORDER BY 1
-- differential
-- end

-- case: cte
WITH t AS (SELECT team_id, COUNT(*) c FROM people GROUP BY team_id) SELECT * FROM t ORDER BY team_id
-- differential
-- end

-- case: recursive_cte
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5) SELECT SUM(i) FROM n
-- differential
-- end

-- case: case_expression
SELECT id, CASE WHEN id < 2 THEN 'low' WHEN id < 4 THEN 'mid' ELSE 'high' END FROM people ORDER BY id
-- differential
-- end

-- case: case_simple
SELECT CASE team_id WHEN 1 THEN 'e' WHEN 2 THEN 's' END FROM people ORDER BY id
-- differential
-- end

-- case: select_without_from
SELECT 1 AS one, 'a' AS letter
-- differential
-- end

-- case: from_dual
SELECT 1 FROM dual
-- differential
-- end

-- case: column_alias_order
SELECT name AS n FROM people ORDER BY n DESC LIMIT 2
-- differential
-- end

-- case: backtick_identifiers
SELECT `name` FROM `people` WHERE `id` = 1
-- differential
-- end

-- case: comments
SELECT /* inline */ 1 -- trailing
-- differential
-- end

-- case: window_row_number
SELECT name, ROW_NUMBER() OVER (ORDER BY id) FROM people ORDER BY id
-- differential
-- end

-- case: window_rank_partition
SELECT name, RANK() OVER (PARTITION BY team_id ORDER BY id) FROM people ORDER BY id
-- differential
-- end

-- case: window_sum_running
SELECT id, SUM(id) OVER (ORDER BY id) FROM people ORDER BY id
-- differential
-- end

-- case: window_lag
SELECT id, LAG(name) OVER (ORDER BY id) FROM people ORDER BY id
-- differential
-- end

-- case: in_list
SELECT name FROM people WHERE id IN (1, 3) ORDER BY id
-- differential
-- end

-- case: between
SELECT id FROM people WHERE id BETWEEN 2 AND 3 ORDER BY id
-- differential
-- end

-- case: like
SELECT name FROM people WHERE name LIKE '%a%' ORDER BY id
-- differential
-- end

-- case: like_case_insensitive
SELECT name FROM people WHERE name LIKE 'ADA'
-- differential
-- end

-- case: is_null
SELECT name FROM people WHERE team_id IS NULL
-- differential
-- end

-- case: null_safe_equal
SELECT NULL <=> NULL, 1 <=> NULL, 1 <=> 1
-- differential
-- end

-- case: limit_zero
SELECT id FROM people LIMIT 0
-- differential
-- end

-- case: order_by_expression
SELECT name FROM people ORDER BY LENGTH(name), name
-- differential
-- end

-- case: count_distinct
SELECT COUNT(DISTINCT team_id), COUNT(team_id), COUNT(*) FROM people
-- differential
-- end

-- case: aggregate_empty
SELECT COUNT(*), SUM(id), MAX(id) FROM people WHERE id > 100
-- differential
-- end

-- case: group_concat
SELECT GROUP_CONCAT(name ORDER BY id SEPARATOR ',') FROM people WHERE team_id = 1
-- differential
-- end

-- case: avg_sum_min_max
SELECT AVG(id), SUM(id), MIN(id), MAX(id) FROM people
-- differential
-- end

# MySQL 8.4 corpus: joins, subqueries, set operations, windows, grouping and expressions.

-- case: wildcard_qualified_star
SELECT p.* FROM people p ORDER BY p.id
-- differential
-- end

-- case: lateral_derived_table
SELECT t.id, x.c FROM teams t, LATERAL (SELECT COUNT(*) AS c FROM people p WHERE p.team_id = t.id) x ORDER BY t.id
-- differential
-- end

-- case: natural_join_derived
SELECT id, name FROM teams NATURAL JOIN (SELECT 1 AS id) x
-- differential
-- end

-- case: straight_join_hint
SELECT t.id FROM teams t STRAIGHT_JOIN people p ON p.team_id = t.id ORDER BY p.id LIMIT 2
-- differential
-- end

-- case: join_using_qualified
SELECT teams.id, name FROM teams JOIN people USING (id) ORDER BY id
-- differential
-- end

-- case: quantified_any_subquery
SELECT t.id FROM teams t WHERE t.id = ANY (SELECT team_id FROM people WHERE team_id IS NOT NULL) ORDER BY t.id
-- differential
-- end

-- case: row_constructor_comparison
SELECT (1, 2) = (1, 2), (1, 2) < (1, 3), (1, NULL) = (1, NULL)
-- differential
-- end

-- case: cte_recursive_bounded
WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM seq WHERE i < 3) SELECT i FROM seq ORDER BY i
-- differential
-- end

-- case: intersect_and_except
SELECT id FROM teams INTERSECT SELECT team_id FROM people ORDER BY id
-- differential
-- end

-- case: except_distinct
SELECT id FROM teams EXCEPT SELECT team_id FROM people ORDER BY id
-- differential
-- end

-- case: parenthesized_union_order_limit
(SELECT id FROM teams) UNION (SELECT team_id FROM people WHERE team_id IS NOT NULL) ORDER BY id LIMIT 3
-- differential
-- end

-- case: limit_bound_parameters
-- bind: int 2
-- bind: int 1
SELECT id FROM people ORDER BY id LIMIT ? OFFSET ?
-- differential
-- end

-- case: select_without_from_where_false
SELECT 1 WHERE 1 = 0
-- differential
-- end

-- case: select_without_from_where_true
SELECT 1 WHERE 1 = 1
-- differential
-- end

-- case: dual_star_rejected
SELECT * FROM dual
-- differential
-- end

-- case: distinct_order_by_unselected_expression
SELECT DISTINCT team_id FROM people ORDER BY team_id + 1
-- differential
-- end

-- case: window_named_frame
SELECT id, SUM(id) OVER w FROM people WINDOW w AS (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) ORDER BY id
-- differential
-- end

-- case: window_range_peers
SELECT team_id, id, COUNT(*) OVER (PARTITION BY team_id ORDER BY id RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) FROM people ORDER BY id
-- differential
-- end

-- case: window_empty_frame
SELECT id, SUM(id) OVER (ORDER BY id ROWS BETWEEN 1 FOLLOWING AND 1 FOLLOWING) FROM people ORDER BY id
-- differential
-- end

-- case: grouping_sets_rollup
SELECT team_id, COUNT(*) FROM people GROUP BY team_id WITH ROLLUP ORDER BY team_id
-- differential
-- end

-- case: grouping_function
SELECT team_id, GROUPING(team_id), COUNT(*) FROM people GROUP BY team_id WITH ROLLUP ORDER BY team_id
-- differential
-- end

-- case: group_concat_max_len_truncation
-- setup: SET SESSION group_concat_max_len = 5
SELECT GROUP_CONCAT(name ORDER BY id SEPARATOR ',') FROM people
-- differential
-- end

-- case: group_concat_distinct
SELECT GROUP_CONCAT(DISTINCT team_id ORDER BY team_id SEPARATOR ',') FROM people
-- differential
-- end

-- case: in_with_null_semantics
SELECT id FROM people WHERE team_id IN (1, NULL) ORDER BY id
-- differential
-- end

-- case: not_in_with_null_semantics
SELECT id FROM people WHERE team_id NOT IN (1, NULL) ORDER BY id
-- differential
-- end

-- case: case_expression_dead_branch
SELECT CASE WHEN 1 = 1 THEN 'ok' ELSE 1 / 0 END
-- differential
-- end

-- case: if_expression_dead_branch
SELECT IF(1 = 1, 'ok', 1 / 0)
-- differential
-- end

-- case: between_null_boundaries
SELECT 1 BETWEEN 1 AND 2, NULL BETWEEN 1 AND 2, 3 BETWEEN NULL AND 5
-- differential
-- end

-- case: regexp_functions_flags
SELECT REGEXP_LIKE('abc', '^A', 'i'), REGEXP_INSTR('abc', 'b'), REGEXP_SUBSTR('abc', 'b'), REGEXP_REPLACE('abc', 'b', 'X')
-- differential
-- end

-- case: cast_convert_mixed
SELECT CAST('12' AS SIGNED), CAST('12.34' AS DECIMAL(6, 2)), CONVERT('abc' USING utf8mb4), CAST('2024-01-01' AS DATETIME)
-- differential
-- end

-- case: duplicate_alias_labels
SELECT 1 AS a, 2 AS a
-- differential
-- end

-- case: cte_column_list
WITH c(a, b) AS (SELECT 1, 2) SELECT a, b FROM c
-- differential
-- end

-- case: having_without_group_by
SELECT COUNT(*) AS c FROM people HAVING COUNT(*) > 0
-- differential
-- end

-- case: order_by_ordinal_and_alias
SELECT id, name AS n FROM people ORDER BY 2 DESC, 1
-- differential
-- end

-- case: count_expression_null_semantics
SELECT COUNT(*), COUNT(team_id), COUNT(DISTINCT team_id) FROM people
-- differential
-- end

-- case: avg_decimal_scale
SELECT AVG(id), AVG(CAST(id AS DECIMAL(10, 2))) FROM people
-- differential
-- end

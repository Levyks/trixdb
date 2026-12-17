# Query blocks that combine grouping, windows, subqueries and ordering, and the
# nullability their columns are described with.

-- case: order_by_count
SELECT team_id, COUNT(*) FROM people GROUP BY team_id ORDER BY COUNT(*) DESC, team_id
-- differential
-- end

-- case: order_by_unselected_aggregate
SELECT team_id FROM people GROUP BY team_id ORDER BY MAX(id) DESC
-- differential
-- end

-- case: order_by_aggregate_expression
SELECT team_id FROM people GROUP BY team_id ORDER BY COUNT(*) * 10 + MIN(id)
-- differential
-- end

-- case: order_by_alias_in_aggregate_expression
SELECT team_id, MIN(id) AS lo FROM people GROUP BY team_id ORDER BY lo + COUNT(*)
-- differential
-- end

-- case: order_by_aggregate_of_plain_rows_collapses
SELECT 1 AS one FROM people ORDER BY COUNT(*)
-- differential
-- end

-- case: order_by_window
SELECT name FROM people ORDER BY ROW_NUMBER() OVER (ORDER BY id DESC)
-- differential
-- end

-- case: order_by_selected_window
SELECT name, RANK() OVER (ORDER BY team_id) AS r FROM people WHERE team_id IS NOT NULL ORDER BY RANK() OVER (ORDER BY team_id) DESC, name
-- differential
-- end

-- case: order_by_subquery
SELECT name FROM people p WHERE team_id IS NOT NULL ORDER BY (SELECT t.name FROM teams t WHERE t.id = p.team_id), name
-- differential
-- end

-- case: order_by_star_and_window
SELECT * FROM teams ORDER BY ROW_NUMBER() OVER (ORDER BY name)
-- differential
-- end

-- case: distinct_order_by_selected_aggregate
SELECT DISTINCT COUNT(*) FROM people GROUP BY team_id ORDER BY COUNT(*)
-- differential
-- end

-- case: distinct_order_by_unselected_aggregate
SELECT DISTINCT team_id FROM people GROUP BY team_id ORDER BY COUNT(*), team_id
-- differential
-- end

-- case: window_over_groups
SELECT team_id, COUNT(*) AS c, RANK() OVER (ORDER BY COUNT(*) DESC) AS r FROM people GROUP BY team_id ORDER BY r, team_id
-- differential
-- end

-- case: window_aggregate_of_aggregate
SELECT team_id, SUM(id), SUM(SUM(id)) OVER (ORDER BY team_id) AS running FROM people WHERE team_id IS NOT NULL GROUP BY team_id ORDER BY team_id
-- differential
-- end

-- case: window_over_groups_of_expression
SELECT team_id + 1 AS k, SUM(COUNT(*)) OVER () AS total FROM people WHERE team_id IS NOT NULL GROUP BY team_id + 1 ORDER BY k
-- differential
-- end

-- case: window_partition_over_groups
SELECT team_id, name, COUNT(*) OVER (PARTITION BY team_id) AS c FROM people GROUP BY team_id, name ORDER BY name
-- differential
-- end

-- case: window_over_ungrouped_column_errors
SELECT team_id, RANK() OVER (ORDER BY name) FROM people GROUP BY team_id
-- differential
-- end

-- case: window_with_having
SELECT team_id, ROW_NUMBER() OVER (ORDER BY team_id) AS n FROM people GROUP BY team_id HAVING COUNT(*) < 2 ORDER BY n
-- differential
-- end

-- case: window_and_subquery
SELECT name, ROW_NUMBER() OVER (ORDER BY id) AS n, (SELECT MAX(id) FROM teams) AS m FROM people ORDER BY id
-- differential
-- end

-- case: having_subquery
SELECT team_id, COUNT(*) FROM people GROUP BY team_id HAVING COUNT(*) > (SELECT COUNT(*) FROM teams WHERE id = 1) ORDER BY team_id
-- differential
-- end

-- case: having_exists
SELECT team_id, COUNT(*) FROM people WHERE team_id IS NOT NULL GROUP BY team_id HAVING EXISTS (SELECT 1 FROM teams WHERE name = 'Sales') ORDER BY team_id
-- differential
-- end

-- case: having_correlated_to_group
SELECT team_id, COUNT(*) FROM people p GROUP BY team_id HAVING COUNT(*) >= (SELECT t.id FROM teams t WHERE t.id = p.team_id) ORDER BY team_id
-- differential
-- end

-- case: having_in_subquery
SELECT team_id FROM people GROUP BY team_id HAVING MIN(id) IN (SELECT id FROM teams) ORDER BY team_id
-- differential
-- end

-- case: subquery_beside_aggregate
SELECT COUNT(*), (SELECT MAX(name) FROM teams) AS m FROM people
-- differential
-- end

-- case: subquery_correlated_to_group
SELECT p.team_id, COUNT(*), (SELECT t.name FROM teams t WHERE t.id = p.team_id) AS n FROM people p GROUP BY p.team_id ORDER BY p.team_id
-- differential
-- end

-- case: aggregate_of_subquery
SELECT SUM((SELECT t.id FROM teams t WHERE t.id = p.team_id)) AS s FROM people p
-- differential
-- end

-- case: nested_scalar_subqueries
SELECT (SELECT (SELECT MAX(id) FROM people) FROM teams WHERE id = 1) AS v FROM teams WHERE id = 2
-- differential
-- end

-- case: nested_in_subqueries
SELECT name FROM people WHERE team_id IN (SELECT id FROM teams WHERE name IN (SELECT name FROM teams WHERE id < 3)) ORDER BY name
-- differential
-- end

-- case: nested_exists
SELECT name FROM teams t WHERE EXISTS (SELECT 1 FROM people p WHERE p.team_id = t.id AND EXISTS (SELECT 1 FROM people q WHERE q.team_id = p.team_id AND q.id <> p.id)) ORDER BY name
-- differential
-- end

-- case: correlated_two_blocks_out
SELECT t.name FROM teams t WHERE EXISTS (SELECT 1 FROM people p WHERE p.id = (SELECT MIN(q.id) FROM people q WHERE q.team_id = t.id)) ORDER BY t.name
-- differential
-- end

-- case: correlated_at_both_depths
SELECT t.name, (SELECT COUNT(*) FROM people p WHERE p.team_id = t.id AND p.id > (SELECT MIN(q.id) FROM people q WHERE q.team_id = t.id AND q.id <= p.id)) AS c FROM teams t ORDER BY t.name
-- differential
-- end

-- case: inner_name_hides_outer
SELECT id, (SELECT (SELECT MAX(id) FROM people WHERE id = teams.id + 1) FROM teams WHERE id = 1) AS v FROM people ORDER BY id
-- differential
-- end

-- case: nested_average
SELECT name FROM people p WHERE id > (SELECT AVG(id) FROM people q WHERE q.id IN (SELECT id FROM people WHERE id < 4)) ORDER BY name
-- differential
-- end

-- case: exists_over_union
SELECT name FROM teams t WHERE EXISTS (SELECT id FROM people WHERE team_id = t.id UNION SELECT id FROM teams WHERE id = 3 AND id = t.id) ORDER BY name
-- differential
-- end

-- case: correlated_derived_aggregate
SELECT name, (SELECT COUNT(*) FROM people p WHERE p.team_id = t.id) AS c FROM teams t ORDER BY (SELECT COUNT(*) FROM people p WHERE p.team_id = t.id) DESC, name
-- differential
-- end

-- case: tuple_in_subquery
SELECT name FROM people WHERE (id, team_id) IN (SELECT id, id FROM teams) ORDER BY name
-- differential
-- end

-- case: tuple_not_in_subquery
SELECT name FROM people WHERE (id, team_id) NOT IN (SELECT id, id FROM teams) ORDER BY name
-- differential
-- end

-- case: tuple_in_subquery_null_is_unknown
SELECT name FROM people WHERE (id, team_id) NOT IN (SELECT 4, 1 FROM teams) ORDER BY name
-- differential
-- end

-- case: compare_any_subquery
SELECT name FROM people WHERE id > ANY (SELECT id FROM teams WHERE id > 1) ORDER BY name
-- differential
-- end

-- case: compare_all_subquery
SELECT name FROM people WHERE id >= ALL (SELECT id FROM teams) ORDER BY name
-- differential
-- end

-- case: compare_all_empty_subquery
SELECT name FROM people WHERE id > ALL (SELECT id FROM teams WHERE id > 9) ORDER BY name
-- differential
-- end

-- case: compare_any_empty_subquery
SELECT name FROM people WHERE id > ANY (SELECT id FROM teams WHERE id > 9) ORDER BY name
-- differential
-- end

-- case: compare_any_value_list
SELECT name FROM people WHERE id = ANY (1, 3) ORDER BY name
-- differential
-- end

-- case: group_by_subquery
SELECT (SELECT t.name FROM teams t WHERE t.id = p.team_id) AS t, COUNT(*) FROM people p GROUP BY p.team_id ORDER BY COUNT(*), p.team_id
-- differential
-- end

-- case: row_in_subquery_beside_filter
SELECT name FROM people WHERE id < 4 AND (id, name) IN (SELECT id, name FROM people WHERE team_id = 1) ORDER BY name
-- differential
-- end

-- case: compare_all_null_subquery
SELECT name FROM people WHERE id > ALL (SELECT team_id FROM people) ORDER BY name
-- differential
-- end

-- case: join_on_subquery
SELECT p.name, t.name AS team FROM people p JOIN teams t ON t.id = p.team_id AND t.id = (SELECT MIN(id) FROM teams) ORDER BY p.name
-- differential
-- end

-- case: left_join_on_exists
SELECT p.name, t.name AS team FROM people p LEFT JOIN teams t ON t.id = p.team_id AND EXISTS (SELECT 1 FROM people q WHERE q.team_id = t.id AND q.id > 2) ORDER BY p.name
-- differential
-- end

-- case: subquery_in_case
SELECT name, CASE WHEN id IN (SELECT team_id FROM people) THEN 'y' ELSE 'n' END AS used FROM teams ORDER BY name
-- differential
-- end

-- case: subquery_in_function
SELECT COALESCE((SELECT name FROM teams WHERE id = 99), 'none') AS v FROM teams WHERE id = 1
-- differential
-- end

-- case: subquery_cardinality_error
SELECT (SELECT id FROM teams) AS v FROM people
-- differential
-- end

-- case: group_by_subquery_alias
SELECT d.c, COUNT(*) FROM (SELECT (SELECT COUNT(*) FROM people p WHERE p.team_id = t.id) AS c FROM teams t) d GROUP BY d.c ORDER BY d.c
-- differential
-- end

-- case: grouped_derived_then_window
SELECT c, SUM(c) OVER (ORDER BY c) AS s FROM (SELECT team_id, COUNT(*) AS c FROM people GROUP BY team_id) d ORDER BY c, s
-- differential
-- end

-- case: left_join_nullability
SELECT p.id, t.id AS tid, t.name FROM people p LEFT JOIN teams t ON t.id = p.team_id ORDER BY p.id
-- differential
-- end

-- case: right_join_nullability
SELECT p.id, t.id AS tid, p.name FROM people p RIGHT JOIN teams t ON t.id = p.team_id ORDER BY t.id, p.id
-- differential
-- end

-- case: inner_join_nullability
SELECT p.id, t.name, p.team_id FROM people p JOIN teams t ON t.id = p.team_id ORDER BY p.id
-- differential
-- end

-- case: union_nullability
SELECT id FROM teams UNION SELECT team_id FROM people
-- differential
-- end

-- case: union_of_required_columns
SELECT id FROM teams UNION ALL SELECT id FROM people
-- differential
-- end

-- case: derived_nullability
SELECT * FROM (SELECT id, name, team_id FROM people) d ORDER BY id
-- differential
-- end

-- case: grouped_extremes_nullability
SELECT team_id, MAX(id), MIN(name), SUM(id), COUNT(*) FROM people GROUP BY team_id ORDER BY team_id
-- differential
-- end

-- case: ungrouped_extremes_nullability
SELECT MAX(id), MIN(name), COUNT(*) FROM people
-- differential
-- end

-- case: arithmetic_nullability
SELECT id + 1, -id, id * 2, id / 2, team_id + 1 FROM people ORDER BY id
-- differential
-- end

-- case: case_nullability
SELECT CASE WHEN id = 1 THEN 1 END, CASE WHEN id = 1 THEN 1 ELSE 2 END, COALESCE(team_id, 0), NULLIF(id, 1) FROM people ORDER BY id
-- differential
-- end

-- case: window_nullability
SELECT ROW_NUMBER() OVER (ORDER BY id), LAG(id) OVER (ORDER BY id), COUNT(*) OVER (ORDER BY id), id FROM people ORDER BY id
-- differential
-- end

-- case: subquery_nullability
SELECT (SELECT 1 FROM teams WHERE id = 1) AS a, id FROM people ORDER BY id
-- differential
-- end

-- case: recursive_nullability
WITH RECURSIVE n (v) AS (SELECT id FROM teams WHERE id = 1 UNION ALL SELECT v + 1 FROM n WHERE v < 3) SELECT v FROM n
-- differential
-- end

-- case: intersect_nullability
SELECT id FROM teams INTERSECT SELECT team_id FROM people
-- differential
-- end

-- case: view_nullability
-- setup: CREATE VIEW qb_v AS SELECT id, name, team_id, id + 1 AS n FROM people
SELECT * FROM qb_v ORDER BY id
-- differential
-- end

-- case: ctas_nullability
-- setup: CREATE TABLE qb_c AS SELECT name, team_id, id + 1 AS n FROM people
SELECT * FROM qb_c ORDER BY name
-- differential
-- end
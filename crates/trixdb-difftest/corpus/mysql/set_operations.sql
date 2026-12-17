# Set operations, lateral bodies, recursion and locking reads over more than one table.

-- case: intersect_all
SELECT team_id FROM people INTERSECT ALL SELECT id FROM teams
-- differential
-- end

-- case: intersect_all_counts
SELECT team_id FROM people INTERSECT ALL (SELECT 1 FROM teams UNION ALL SELECT 2 FROM teams)
-- differential
-- end

-- case: except_all
SELECT team_id FROM people EXCEPT ALL SELECT id FROM teams
-- differential
-- end

-- case: except_all_nulls
SELECT team_id FROM people EXCEPT ALL SELECT team_id FROM people WHERE team_id IS NULL
-- differential
-- end

-- case: intersect_after_union
SELECT id FROM teams WHERE id = 1 UNION SELECT id FROM teams WHERE id = 2 INTERSECT SELECT id FROM teams WHERE id = 2
-- differential
-- end

-- case: intersect_after_union_parenthesised
SELECT id FROM teams WHERE id = 1 UNION (SELECT id FROM teams WHERE id = 2 INTERSECT SELECT id FROM teams WHERE id = 2)
-- differential
-- end

-- case: union_all_then_union
SELECT id FROM teams UNION ALL SELECT id FROM teams UNION SELECT id FROM teams
-- differential
-- end

-- case: union_then_union_all
SELECT id FROM teams UNION SELECT id FROM teams UNION ALL SELECT id FROM teams
-- differential
-- end

-- case: except_chain
SELECT id FROM people EXCEPT SELECT 1 FROM teams EXCEPT SELECT 2 FROM teams
-- differential
-- end

-- case: union_number_and_text
SELECT id FROM teams UNION SELECT name FROM teams
-- differential
-- end

-- case: union_null_and_text
SELECT NULL AS v FROM teams WHERE id = 1 UNION SELECT name FROM teams WHERE id = 1
-- differential
-- end

-- case: union_integer_and_decimal
SELECT id FROM teams WHERE id = 1 UNION ALL SELECT 2.5 FROM teams WHERE id = 1
-- differential
-- end

-- case: union_column_count
SELECT id, name FROM teams UNION SELECT id FROM teams
-- differential
-- end

-- case: union_order_by_name
SELECT id AS a FROM teams UNION SELECT team_id FROM people WHERE team_id IS NOT NULL ORDER BY a DESC
-- differential
-- end

-- case: union_order_by_position
SELECT name FROM teams UNION SELECT name FROM people ORDER BY 1
-- differential
-- end

-- case: union_in_derived
SELECT COUNT(*) FROM (SELECT id FROM teams UNION ALL SELECT id FROM people) d
-- differential
-- end

-- case: union_in_subquery
SELECT name FROM people WHERE id IN (SELECT 1 FROM teams UNION SELECT 3 FROM teams) ORDER BY name
-- differential
-- end

-- case: lateral_join
SELECT t.name, d.n FROM teams t JOIN LATERAL (SELECT COUNT(*) AS n FROM people p WHERE p.team_id = t.id) d ON 1 = 1 ORDER BY t.name
-- differential
-- end

-- case: lateral_left_join
SELECT t.name, d.name AS person FROM teams t LEFT JOIN LATERAL (SELECT p.name FROM people p WHERE p.team_id = t.id) d ON 1 = 1 ORDER BY t.name, d.name
-- differential
-- end

-- case: lateral_after_comma
SELECT t.name, d.n FROM teams t, LATERAL (SELECT COUNT(*) AS n FROM people p WHERE p.team_id = t.id) d ORDER BY t.name
-- differential
-- end

-- case: lateral_two_items_back
SELECT t.id, p.id AS pid, d.s FROM teams t, people p, LATERAL (SELECT t.id * 10 + p.id AS s FROM teams x WHERE x.id = 1) d WHERE p.team_id = t.id ORDER BY t.id, p.id
-- differential
-- end

-- case: lateral_on_condition
SELECT t.name, d.id FROM teams t LEFT JOIN LATERAL (SELECT p.id FROM people p WHERE p.team_id = t.id) d ON d.id > 1 ORDER BY t.name, d.id
-- differential
-- end

-- case: lateral_alone
SELECT d.id FROM LATERAL (SELECT id FROM teams) d ORDER BY d.id
-- differential
-- end

-- case: derived_cannot_look_sideways
SELECT t.name, d.n FROM teams t, (SELECT COUNT(*) AS n FROM people p WHERE p.team_id = t.id) d
-- differential
-- end

-- case: lateral_in_subquery
SELECT t.name FROM teams t WHERE EXISTS (SELECT 1 FROM people p, LATERAL (SELECT p.id + t.id AS s FROM teams x WHERE x.id = 1) d WHERE d.s = 5) ORDER BY t.name
-- differential
-- end

-- case: for_update_join
SELECT p.name FROM people p JOIN teams t ON t.id = p.team_id ORDER BY p.name FOR UPDATE
-- differential
-- end

-- case: for_update_skip_locked
SELECT name FROM people ORDER BY name FOR UPDATE SKIP LOCKED
-- differential
-- end

-- case: for_update_unknown
SELECT p.name FROM people p FOR UPDATE OF zz
-- differential
-- end

-- case: for_update_aggregate
SELECT COUNT(*) FROM people FOR UPDATE
-- differential
-- end

-- case: for_update_distinct
SELECT DISTINCT team_id FROM people FOR UPDATE
-- differential
-- end

-- case: for_update_of_tables
SELECT p.name FROM people p JOIN teams t ON t.id = p.team_id ORDER BY p.name FOR UPDATE OF p, t
-- differential
-- end

-- case: for_update_and_share
SELECT p.name FROM people p JOIN teams t ON t.id = p.team_id ORDER BY p.name FOR UPDATE OF p FOR SHARE OF t
-- differential
-- end

-- case: for_update_repeated
SELECT name FROM people FOR UPDATE OF people FOR SHARE OF people
-- differential
-- end

-- case: union_date_and_text
SELECT DATE '2024-01-02' AS d UNION SELECT 'x'
-- differential
-- end

-- case: union_date_and_datetime
SELECT DATE '2024-01-02' AS d UNION ALL SELECT TIMESTAMP '2024-01-02 03:04:05'
-- differential
-- end

-- case: recursive_counts
WITH RECURSIVE n (v) AS (SELECT 1 UNION ALL SELECT v + 1 FROM n WHERE v < 5) SELECT v FROM n
-- differential
-- end

-- case: recursive_distinct_stops_a_cycle
WITH RECURSIVE n (v) AS (SELECT 1 UNION SELECT v % 3 + 1 FROM n) SELECT v FROM n
-- differential
-- end

-- case: recursive_limit
WITH RECURSIVE n (v) AS (SELECT 1 UNION ALL SELECT v + 1 FROM n LIMIT 4) SELECT v FROM n
-- differential
-- end

-- case: recursive_limit_offset
WITH RECURSIVE n (v) AS (SELECT 1 UNION ALL SELECT v + 1 FROM n LIMIT 2 OFFSET 3) SELECT v FROM n
-- differential
-- end

-- case: recursive_too_deep
WITH RECURSIVE n (v) AS (SELECT 1 UNION ALL SELECT v + 1 FROM n) SELECT COUNT(*) FROM n
-- differential
-- end

-- case: recursive_in_subquery
WITH RECURSIVE n (v) AS (SELECT 1 UNION ALL SELECT v + 1 FROM n WHERE v < 3) SELECT name FROM people WHERE id IN (SELECT v FROM n) ORDER BY name
-- differential
-- end

-- case: recursive_two_entries
WITH RECURSIVE a (v) AS (SELECT 1 UNION ALL SELECT v + 1 FROM a WHERE v < 3), b (w) AS (SELECT v * 10 FROM a) SELECT w FROM b ORDER BY w
-- differential
-- end

-- case: recursive_order_by_rejected
WITH RECURSIVE n (v) AS (SELECT 1 UNION ALL SELECT v + 1 FROM n WHERE v < 3 ORDER BY v) SELECT v FROM n
-- differential
-- end
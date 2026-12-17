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

-- case: minus_all
SELECT team_id FROM people MINUS ALL SELECT id FROM teams
-- differential
-- end

-- case: for_update_of_columns
SELECT p.name FROM people p JOIN teams t ON t.id = p.team_id ORDER BY p.name FOR UPDATE OF p.name, t.name
-- differential
-- end

-- case: for_update_of_table_name
SELECT p.name FROM people p FOR UPDATE OF p
-- differential
-- end

-- case: for_update_union
SELECT id FROM teams UNION SELECT id FROM people FOR UPDATE
-- differential
-- end

-- case: for_update_grouped
SELECT team_id FROM people GROUP BY team_id FOR UPDATE
-- differential
-- end

-- case: for_update_analytic
SELECT name, ROW_NUMBER() OVER (ORDER BY id) AS n FROM people FOR UPDATE
-- differential
-- end

-- case: union_date_and_text
SELECT SYSDATE FROM dual UNION SELECT 'x' FROM dual
-- differential
-- end

-- case: union_date_and_timestamp
SELECT DATE '2024-01-02' AS d FROM dual UNION ALL SELECT TIMESTAMP '2024-01-02 03:04:05' FROM dual
-- differential
-- end

-- case: cross_apply
SELECT t.name, d.id FROM teams t CROSS APPLY (SELECT p.id FROM people p WHERE p.team_id = t.id) d ORDER BY t.name, d.id
-- differential
-- end

-- case: outer_apply
SELECT t.name, d.id FROM teams t OUTER APPLY (SELECT p.id FROM people p WHERE p.team_id = t.id) d ORDER BY t.name, d.id
-- differential
-- end
# Ported from dbsaci tests/corpus/ansi_aggregates.sql by review/oracle/tools/port_corpus.py.


-- case: count_star
-- source: ansi_aggregates::count_star
SELECT COUNT(*) FROM people
-- expect:
4
-- end

-- case: count_column_skips_null
-- source: ansi_aggregates::count_column_skips_null
SELECT COUNT(team_id) FROM people
-- expect:
3
-- end

-- case: sum
-- source: ansi_aggregates::sum
SELECT SUM(id) FROM people
-- expect:
10
-- end

-- case: avg_is_fractional
-- source: ansi_aggregates::avg_is_fractional
SELECT AVG(id) FROM people
-- expect:
2.5
-- end

-- case: min_max
-- source: ansi_aggregates::min_max
SELECT MIN(id), MAX(id) FROM people
-- expect:
1 | 4
-- end

-- case: group_by_counts
-- source: ansi_aggregates::group_by_counts
SELECT team_id, COUNT(*) FROM people WHERE team_id IS NOT NULL GROUP BY team_id ORDER BY team_id
-- expect:
1 | 2
2 | 1
-- end

-- case: group_by_having
-- source: ansi_aggregates::group_by_having
SELECT team_id, COUNT(*) FROM people GROUP BY team_id HAVING COUNT(*) > 1 ORDER BY team_id
-- expect:
1 | 2
-- end

-- case: count_distinct
-- source: ansi_aggregates::count_distinct
SELECT COUNT(DISTINCT team_id) FROM people
-- expect:
2
-- end

-- case: aggregate_over_empty_set_is_null
-- source: ansi_aggregates::aggregate_over_empty_set_is_null
SELECT MAX(id) FROM people WHERE id > 100
-- expect:
NULL
-- end

-- case: count_over_empty_set_is_zero
-- source: ansi_aggregates::count_over_empty_set_is_zero
SELECT COUNT(*) FROM people WHERE id > 100
-- expect:
0
-- end

-- case: sum_filtered
-- source: ansi_aggregates::sum_filtered
SELECT SUM(id) FROM people WHERE team_id = 1
-- expect:
3
-- end

# Ported from dbsaci tests/corpus/ansi_setops.sql by review/oracle/tools/port_corpus.py.


-- case: union_deduplicates
-- source: ansi_setops::union_deduplicates
SELECT team_id FROM people WHERE team_id IS NOT NULL UNION SELECT id FROM teams ORDER BY 1
-- expect:
1
2
3
-- end

-- case: union_all_keeps_duplicates
-- source: ansi_setops::union_all_keeps_duplicates
SELECT COUNT(*) FROM (SELECT team_id FROM people WHERE team_id IS NOT NULL UNION ALL SELECT id FROM teams) q
-- expect:
6
-- end

-- case: intersect
-- source: ansi_setops::intersect
SELECT id FROM teams INTERSECT SELECT team_id FROM people ORDER BY 1
-- expect:
1
2
-- end

-- case: except
-- source: ansi_setops::except
SELECT id FROM teams EXCEPT SELECT team_id FROM people WHERE team_id IS NOT NULL ORDER BY 1
-- expect:
3
-- end

-- case: minus_is_rewritten_to_except
-- source: ansi_setops::minus_is_rewritten_to_except
SELECT id FROM teams MINUS SELECT team_id FROM people WHERE team_id IS NOT NULL ORDER BY 1
-- expect:
3
-- end

-- case: union_of_literals
-- source: ansi_setops::union_of_literals
SELECT 1 FROM DUAL UNION SELECT 2 FROM DUAL ORDER BY 1
-- expect:
1
2
-- end

# ported-from: sybil/tests/corpus/pivot.sql
# port-note: fixture/setup/teardown scaffolding has been mechanically converted from PostgreSQL spelling to Oracle dialect where required.
# PIVOT / UNPIVOT. Oracle reporting queries lean on these heavily; PostgreSQL
# has no native syntax, so DbSaci lowers them to conditional aggregation and a
# LATERAL VALUES unnest respectively.

-- fixture: CREATE TABLE sales_q (region VARCHAR2(10), quarter VARCHAR2(2), amt NUMBER)
-- fixture: TRUNCATE sales_q
-- fixture: INSERT INTO sales_q VALUES ('East','Q1',10)
-- fixture: INSERT INTO sales_q VALUES ('East','Q2',20)
-- fixture: INSERT INTO sales_q VALUES ('West','Q1',5)
-- fixture: INSERT INTO sales_q VALUES ('West','Q2',7)
-- fixture: CREATE TABLE wide_scores (student VARCHAR2(10), math NUMBER, sci NUMBER)
-- fixture: TRUNCATE wide_scores
-- fixture: INSERT INTO wide_scores VALUES ('Ann',90,85)
-- fixture: INSERT INTO wide_scores VALUES ('Bo',70,95)


-- case: pivot_sum_by_quarter
# source: sybil:pivot::pivot_sum_by_quarter
SELECT * FROM (SELECT region, quarter, amt FROM sales_q) src
PIVOT (SUM(amt) FOR quarter IN ('Q1' AS q1, 'Q2' AS q2))
ORDER BY region
-- expect:
East | 10 | 20
West | 5 | 7
-- end


-- case: pivot_without_correlation_name
# source: sybil:pivot::pivot_without_correlation_name
SELECT * FROM (SELECT quarter, amt FROM sales_q)
PIVOT (SUM(amt) FOR quarter IN ('Q1' AS q1, 'Q2' AS q2))
-- expect:
15 | 27
-- end


-- case: unpivot_columns_to_rows
# source: sybil:pivot::unpivot_columns_to_rows
SELECT student, subject, score
FROM wide_scores
UNPIVOT (score FOR subject IN (math AS 'MATH', sci AS 'SCI'))
ORDER BY student, subject
-- expect:
Ann | MATH | 90
Ann | SCI | 85
Bo | MATH | 70
Bo | SCI | 95
-- end


-- case: unpivot_excludes_nulls_by_default
# source: sybil:pivot::unpivot_excludes_nulls_by_default
-- setup: INSERT INTO wide_scores VALUES ('Zoe', NULL, 42)
SELECT student, subject, score
FROM wide_scores
UNPIVOT (score FOR subject IN (math AS 'MATH', sci AS 'SCI'))
WHERE student = 'Zoe'
ORDER BY subject
-- expect:
Zoe | SCI | 42
-- end


-- case: unpivot_include_nulls_keeps_them
# source: sybil:pivot::unpivot_include_nulls_keeps_them
-- setup: INSERT INTO wide_scores VALUES ('Zoe', NULL, 42)
SELECT student, subject, score
FROM wide_scores
UNPIVOT INCLUDE NULLS (score FOR subject IN (math AS 'MATH', sci AS 'SCI'))
WHERE student = 'Zoe'
ORDER BY subject
-- expect:
Zoe | MATH | NULL
Zoe | SCI | 42
-- end

# Window definitions, frames and the functions that read them.

-- case: named_window
SELECT id, SUM(id) OVER w AS s FROM people WINDOW w AS (ORDER BY id) ORDER BY id
-- differential
-- end

-- case: named_window_extended
SELECT id, SUM(id) OVER (w ORDER BY id) AS s, COUNT(*) OVER w AS c FROM people WINDOW w AS (PARTITION BY team_id) ORDER BY id
-- differential
-- end

-- case: named_window_with_frame
SELECT id, SUM(id) OVER (w ROWS 1 PRECEDING) AS s FROM people WINDOW w AS (ORDER BY id) ORDER BY id
-- differential
-- end

-- case: named_window_based_on_later_one
SELECT id, RANK() OVER b AS r FROM people WINDOW b AS (a ORDER BY id), a AS (PARTITION BY team_id) ORDER BY id
-- differential
-- end

-- case: named_window_undefined
SELECT SUM(id) OVER w FROM people
-- differential
-- end

-- case: named_window_duplicate
SELECT SUM(id) OVER w FROM people WINDOW w AS (), w AS (ORDER BY id)
-- differential
-- end

-- case: named_window_circular
SELECT SUM(id) OVER a FROM people WINDOW a AS (b), b AS (a)
-- differential
-- end

-- case: named_window_repartitioned
SELECT SUM(id) OVER (w PARTITION BY id) FROM people WINDOW w AS ()
-- differential
-- end

-- case: named_window_reordered
SELECT SUM(id) OVER (w ORDER BY name) FROM people WINDOW w AS (ORDER BY id)
-- differential
-- end

-- case: named_window_framed_base
SELECT SUM(id) OVER (w ORDER BY id) FROM people WINDOW w AS (ROWS UNBOUNDED PRECEDING)
-- differential
-- end

-- case: named_window_in_order_by
SELECT name FROM people WINDOW w AS (ORDER BY id DESC) ORDER BY ROW_NUMBER() OVER w
-- differential
-- end

-- case: named_window_over_groups
SELECT team_id, SUM(COUNT(*)) OVER w AS s FROM people GROUP BY team_id WINDOW w AS (ORDER BY team_id) ORDER BY team_id
-- differential
-- end

-- case: range_offset
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT n, SUM(n) OVER (ORDER BY n RANGE BETWEEN 2 PRECEDING AND 1 FOLLOWING) AS s FROM win_n ORDER BY n, id
-- differential
-- end

-- case: range_offset_descending
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT n, COUNT(*) OVER (ORDER BY n DESC RANGE BETWEEN 2 PRECEDING AND CURRENT ROW) AS c FROM win_n ORDER BY n, id
-- differential
-- end

-- case: range_offset_following_only
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT n, SUM(n) OVER (ORDER BY n RANGE BETWEEN 1 FOLLOWING AND 3 FOLLOWING) AS s FROM win_n ORDER BY n, id
-- differential
-- end

-- case: range_offset_preceding_only
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT n, MAX(id) OVER (ORDER BY n RANGE BETWEEN 3 PRECEDING AND 1 PRECEDING) AS m FROM win_n WHERE n IS NOT NULL ORDER BY n, id
-- differential
-- end

-- case: range_offset_fraction
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT n, COUNT(*) OVER (ORDER BY n RANGE BETWEEN 1.5 PRECEDING AND 0.5 FOLLOWING) AS c FROM win_n ORDER BY n, id
-- differential
-- end

-- case: range_offset_first_value
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT n, FIRST_VALUE(n) OVER (ORDER BY n RANGE 2 PRECEDING) AS f, LAST_VALUE(n) OVER (ORDER BY n RANGE BETWEEN CURRENT ROW AND 2 FOLLOWING) AS l FROM win_n WHERE n IS NOT NULL ORDER BY n, id
-- differential
-- end

-- case: range_offset_dates
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT id, COUNT(*) OVER (ORDER BY d RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) AS c FROM win_n ORDER BY id
-- differential
-- end

-- case: range_offset_needs_one_key
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT SUM(n) OVER (ORDER BY n, id RANGE 1 PRECEDING) FROM win_n
-- differential
-- end

-- case: range_offset_needs_number
SELECT COUNT(*) OVER (ORDER BY name RANGE 1 PRECEDING) FROM people
-- differential
-- end

-- case: range_offset_without_order
SELECT COUNT(*) OVER (RANGE 1 PRECEDING) FROM people
-- differential
-- end

-- case: frame_negative_offset
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT SUM(n) OVER (ORDER BY n ROWS -1 PRECEDING) FROM win_n
-- differential
-- end

-- case: frame_null_offset
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT SUM(n) OVER (ORDER BY n ROWS NULL PRECEDING) FROM win_n
-- differential
-- end

-- case: frame_ends_before_start
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT SUM(n) OVER (ORDER BY n ROWS BETWEEN CURRENT ROW AND 1 PRECEDING) FROM win_n
-- differential
-- end

-- case: frame_starts_unbounded_following
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT SUM(n) OVER (ORDER BY n ROWS BETWEEN UNBOUNDED FOLLOWING AND UNBOUNDED FOLLOWING) FROM win_n
-- differential
-- end

-- case: frame_start_following_shorthand
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT SUM(n) OVER (ORDER BY n ROWS 1 FOLLOWING) FROM win_n
-- differential
-- end

-- case: rows_frame_empty
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT id, SUM(id) OVER (ORDER BY id ROWS BETWEEN 2 PRECEDING AND 1 PRECEDING) AS s FROM win_n ORDER BY id
-- differential
-- end

-- case: rows_frame_sliding_extremes
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT id, MIN(n) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) AS lo, MAX(n) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) AS hi FROM win_n ORDER BY id
-- differential
-- end

-- case: rows_frame_without_order
SELECT COUNT(*) OVER (ROWS UNBOUNDED PRECEDING) FROM teams
-- differential
-- end

-- case: rank_without_order
SELECT RANK() OVER () AS r, ROW_NUMBER() OVER () AS n FROM teams WHERE id = 1
-- differential
-- end

-- case: groups_frame
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT n, SUM(n) OVER (ORDER BY n GROUPS BETWEEN 1 PRECEDING AND CURRENT ROW) AS s FROM win_n ORDER BY n, id
-- differential
-- end

-- case: groups_frame_following
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT n, COUNT(*) OVER (ORDER BY n GROUPS BETWEEN 1 FOLLOWING AND 2 FOLLOWING) AS c FROM win_n ORDER BY n, id
-- differential
-- end

-- case: last_value_ignore_nulls
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT id, LAST_VALUE(n) IGNORE NULLS OVER (ORDER BY id) AS v FROM win_n ORDER BY id
-- differential
-- end

-- case: first_value_ignore_nulls
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT id, FIRST_VALUE(n) IGNORE NULLS OVER (ORDER BY id ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) AS v FROM win_n ORDER BY id
-- differential
-- end

-- case: lag_lead_ignore_nulls
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT id, LAG(n, 1, -1) IGNORE NULLS OVER (ORDER BY id) AS p, LEAD(n) IGNORE NULLS OVER (ORDER BY id) AS q FROM win_n ORDER BY id
-- differential
-- end

-- case: lag_respect_nulls
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT id, LAG(n) RESPECT NULLS OVER (ORDER BY id) AS p FROM win_n ORDER BY id
-- differential
-- end

-- case: lag_lead_defaults
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT id, LAG(id, 2, 0) OVER (ORDER BY id) AS p, LEAD(id, 0) OVER (ORDER BY id) AS q FROM win_n ORDER BY id
-- differential
-- end

-- case: nth_value
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT id, NTH_VALUE(n, 2) OVER (ORDER BY id) AS v FROM win_n ORDER BY id
-- differential
-- end

-- case: nth_value_zero
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT NTH_VALUE(n, 0) OVER (ORDER BY id) AS v FROM win_n
-- differential
-- end

-- case: ntile_uneven
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT id, NTILE(3) OVER (ORDER BY id) AS t FROM win_n ORDER BY id
-- differential
-- end

-- case: ntile_zero
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT NTILE(0) OVER (ORDER BY id) AS t FROM win_n
-- differential
-- end

-- case: distributions
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT id, ROUND(PERCENT_RANK() OVER (ORDER BY n), 4) AS p, ROUND(CUME_DIST() OVER (ORDER BY n), 4) AS c FROM win_n ORDER BY id
-- differential
-- end

-- case: count_distinct_over
SELECT id, COUNT(DISTINCT team_id) OVER (PARTITION BY team_id) AS c FROM people ORDER BY id
-- differential
-- end

-- case: window_in_where
SELECT id FROM people WHERE ROW_NUMBER() OVER (ORDER BY id) = 1
-- differential
-- end

-- case: window_in_group_by
SELECT COUNT(*) FROM people GROUP BY ROW_NUMBER() OVER (ORDER BY id)
-- differential
-- end

-- case: window_nested
SELECT SUM(ROW_NUMBER() OVER (ORDER BY id)) OVER () FROM people
-- differential
-- end

-- case: window_distinct_rows
SELECT DISTINCT COUNT(*) OVER (PARTITION BY team_id) AS c FROM people ORDER BY c
-- differential
-- end

-- case: window_partition_null_group
-- setup: CREATE TABLE win_n (id NUMBER PRIMARY KEY, n NUMBER, d DATE)
-- setup: INSERT INTO win_n VALUES (1, 1, DATE '2024-03-01')
-- setup: INSERT INTO win_n VALUES (2, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (3, 2, DATE '2024-03-02')
-- setup: INSERT INTO win_n VALUES (4, 4, DATE '2024-03-04')
-- setup: INSERT INTO win_n VALUES (5, NULL, DATE '2024-03-05')
-- setup: INSERT INTO win_n VALUES (6, 7, DATE '2024-03-09')
-- setup: INSERT INTO win_n VALUES (7, NULL, DATE '2024-03-10')
-- setup: INSERT INTO win_n VALUES (8, 5, DATE '2024-03-11')
SELECT id, COUNT(*) OVER (PARTITION BY n) AS c FROM win_n ORDER BY id
-- differential
-- end
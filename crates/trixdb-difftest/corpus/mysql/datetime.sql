# MySQL corpus: date and time functions. No authored goldens: the reference server decides.

-- case: date_literals
SELECT DATE '2024-03-05', TIME '10:20:30', TIMESTAMP '2024-03-05 10:20:30'
-- differential
-- end

-- case: date_parts
SELECT YEAR('2024-03-05'), MONTH('2024-03-05'), DAY('2024-03-05'), DAYOFMONTH('2024-03-05')
-- differential
-- end

-- case: time_parts
SELECT HOUR('10:20:30'), MINUTE('10:20:30'), SECOND('10:20:30')
-- differential
-- end

-- case: dayofweek_fns
SELECT DAYOFWEEK('2024-03-05'), WEEKDAY('2024-03-05'), DAYOFYEAR('2024-03-05'), DAYNAME('2024-03-05'), MONTHNAME('2024-03-05')
-- differential
-- end

-- case: quarter_week
SELECT QUARTER('2024-03-05'), WEEK('2024-03-05'), WEEKOFYEAR('2024-03-05'), YEARWEEK('2024-03-05')
-- differential
-- end

-- case: date_add_sub
SELECT DATE_ADD('2024-01-31', INTERVAL 1 MONTH), DATE_SUB('2024-03-01', INTERVAL 1 DAY), '2024-01-01' + INTERVAL 10 DAY
-- differential
-- end

-- case: date_add_units
SELECT DATE_ADD('2024-01-01 00:00:00', INTERVAL 90 MINUTE), DATE_ADD('2024-01-01', INTERVAL 1 YEAR), DATE_ADD('2024-01-01', INTERVAL 2 WEEK)
-- differential
-- end

-- case: datediff
SELECT DATEDIFF('2024-03-05', '2024-01-01'), DATEDIFF('2024-01-01', '2024-03-05')
-- differential
-- end

-- case: timestampdiff
SELECT TIMESTAMPDIFF(DAY, '2024-01-01', '2024-03-05'), TIMESTAMPDIFF(MONTH, '2024-01-31', '2024-03-30'), TIMESTAMPDIFF(HOUR, '2024-01-01 00:00:00', '2024-01-02 06:00:00')
-- differential
-- end

-- case: timestampadd
SELECT TIMESTAMPADD(DAY, 3, '2024-01-01'), TIMESTAMPADD(HOUR, 5, '2024-01-01 00:00:00')
-- differential
-- end

-- case: date_format
SELECT DATE_FORMAT('2024-03-05 14:07:09', '%Y-%m-%d %H:%i:%s'), DATE_FORMAT('2024-03-05', '%W %M %e, %Y'), DATE_FORMAT('2024-03-05 14:07:09', '%l:%i %p')
-- differential
-- end

-- case: str_to_date
SELECT STR_TO_DATE('05/03/2024', '%d/%m/%Y'), STR_TO_DATE('2024-03-05 10:20:30', '%Y-%m-%d %H:%i:%s')
-- differential
-- end

-- case: last_day
SELECT LAST_DAY('2024-02-10'), LAST_DAY('2023-02-10')
-- differential
-- end

-- case: makedate_maketime
SELECT MAKEDATE(2024, 60), MAKETIME(10, 20, 30)
-- differential
-- end

-- case: time_arith
SELECT ADDTIME('10:00:00', '02:30:00'), SUBTIME('10:00:00', '00:30:00'), TIMEDIFF('12:00:00', '10:30:00')
-- differential
-- end

-- case: time_to_sec
SELECT TIME_TO_SEC('01:00:30'), SEC_TO_TIME(3661)
-- differential
-- end

-- case: to_days
SELECT TO_DAYS('2024-03-05'), FROM_DAYS(739315)
-- differential
-- end

-- case: unix_timestamp
SELECT UNIX_TIMESTAMP('2024-03-05 00:00:00'), FROM_UNIXTIME(0)
-- differential
-- end

-- case: extract_fn
SELECT EXTRACT(YEAR FROM '2024-03-05'), EXTRACT(MONTH FROM '2024-03-05'), EXTRACT(DAY_HOUR FROM '2024-03-05 10:00:00')
-- differential
-- end

-- case: date_fn_on_datetime
SELECT DATE('2024-03-05 10:20:30'), TIME('2024-03-05 10:20:30')
-- differential
-- end

-- case: date_compare
SELECT '2024-03-05' < '2024-03-06', DATE '2024-03-05' = '2024-03-05'
-- differential
-- end

-- case: datetime_fraction
SELECT CAST('2024-03-05 10:20:30.123456' AS DATETIME(6)), CAST('2024-03-05 10:20:30.5' AS DATETIME(1))
-- differential
-- end

-- case: invalid_date
SELECT CAST('2024-02-30' AS DATE), DATE('not a date')
-- differential
-- end

-- case: add_months_edge
SELECT DATE_ADD('2024-01-31', INTERVAL 1 MONTH), DATE_ADD('2023-01-31', INTERVAL 1 MONTH), DATE_ADD('2024-02-29', INTERVAL 1 YEAR)
-- differential
-- end

-- case: period_fns
SELECT PERIOD_ADD(202401, 3), PERIOD_DIFF(202403, 202401)
-- differential
-- end

-- case: get_format
SELECT GET_FORMAT(DATE, 'ISO')
-- differential
-- end

-- case: now_shape
SELECT CHAR_LENGTH(NOW()) >= 19, CURDATE() = DATE(NOW()), YEAR(CURRENT_TIMESTAMP) > 2000
-- differential
-- end

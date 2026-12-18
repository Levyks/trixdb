# MySQL 8.4 partition routing and metadata.

-- case: partition_range_columns_tuple_rows
-- setup: CREATE TABLE pt_rc (a INT, b INT, v INT) PARTITION BY RANGE COLUMNS(a,b) (PARTITION p0 VALUES LESS THAN (10,10), PARTITION p1 VALUES LESS THAN (10,20), PARTITION pm VALUES LESS THAN (MAXVALUE,MAXVALUE))
-- setup: INSERT INTO pt_rc VALUES (9,99,1), (10,9,2), (10,10,3), (10,20,4), (NULL,1,5)
SELECT a,b,v FROM pt_rc ORDER BY v
-- differential
-- end

-- case: partition_range_columns_update
-- setup: CREATE TABLE pt_ru (a INT, b INT, v INT) PARTITION BY RANGE COLUMNS(a,b) (PARTITION p0 VALUES LESS THAN (10,10), PARTITION p1 VALUES LESS THAN (10,20), PARTITION pm VALUES LESS THAN (MAXVALUE,MAXVALUE))
-- setup: INSERT INTO pt_ru VALUES (10,10,1), (10,20,2)
-- setup: UPDATE pt_ru SET b=5 WHERE a=10 AND b=10
SELECT a,b,v FROM pt_ru WHERE a=10 AND b=5 ORDER BY v
-- differential
-- end

-- case: partition_range_columns_metadata
-- setup: CREATE TABLE pt_rm (a INT, b INT) PARTITION BY RANGE COLUMNS(a,b) (PARTITION p0 VALUES LESS THAN (10,10), PARTITION pm VALUES LESS THAN (MAXVALUE,MAXVALUE))
SELECT PARTITION_NAME,PARTITION_METHOD,PARTITION_EXPRESSION,PARTITION_DESCRIPTION FROM information_schema.partitions WHERE table_schema=DATABASE() AND table_name='pt_rm' ORDER BY PARTITION_ORDINAL_POSITION
-- differential
-- end

-- case: partition_list_columns_tuple_rows
-- setup: CREATE TABLE pt_lc (a INT, b INT, v INT) PARTITION BY LIST COLUMNS(a,b) (PARTITION p0 VALUES IN ((1,1),(NULL,2)), PARTITION p1 VALUES IN ((3,3)))
-- setup: INSERT INTO pt_lc VALUES (1,1,1),(NULL,2,2),(3,3,3)
SELECT a,b,v FROM pt_lc ORDER BY v
-- differential
-- end

-- case: partition_list_columns_metadata
-- setup: CREATE TABLE pt_lm (a INT, b INT) PARTITION BY LIST COLUMNS(a,b) (PARTITION p0 VALUES IN ((1,1),(NULL,2)), PARTITION p1 VALUES IN ((3,3)))
SELECT PARTITION_NAME,PARTITION_METHOD,PARTITION_EXPRESSION,PARTITION_DESCRIPTION FROM information_schema.partitions WHERE table_schema=DATABASE() AND table_name='pt_lm' ORDER BY PARTITION_ORDINAL_POSITION
-- differential
-- end

-- case: partition_list_reject_unmapped
-- setup: CREATE TABLE pt_lr (a INT) PARTITION BY LIST(a) (PARTITION p0 VALUES IN (1,2), PARTITION p1 VALUES IN (3))
INSERT INTO pt_lr VALUES (1),(4)
-- differential
-- end

-- case: partition_range_reject_upper
-- setup: CREATE TABLE pt_rr (a INT) PARTITION BY RANGE(a) (PARTITION p0 VALUES LESS THAN (10))
INSERT INTO pt_rr VALUES (1),(10)
-- differential
-- end

-- case: partition_hash_linear_rows
-- setup: CREATE TABLE pt_lh (id INT PRIMARY KEY, v INT) PARTITION BY LINEAR HASH(id) PARTITIONS 3
-- setup: INSERT INTO pt_lh VALUES (1,1),(2,2),(3,3),(4,4)
-- setup: UPDATE pt_lh SET id=8 WHERE id=2
SELECT id,v FROM pt_lh ORDER BY id
-- differential
-- end

-- case: partition_hash_linear_metadata
-- setup: CREATE TABLE pt_lhm (id INT) PARTITION BY LINEAR HASH(id) PARTITIONS 3
SELECT PARTITION_NAME,PARTITION_METHOD,PARTITION_EXPRESSION,PARTITION_DESCRIPTION FROM information_schema.partitions WHERE table_schema=DATABASE() AND table_name='pt_lhm' ORDER BY PARTITION_ORDINAL_POSITION
-- differential
-- end

-- case: partition_key_implicit_rows
-- setup: CREATE TABLE pt_ki (id INT PRIMARY KEY, v INT) PARTITION BY KEY() PARTITIONS 4
-- setup: INSERT INTO pt_ki VALUES (1,10),(2,20),(3,30)
-- setup: UPDATE pt_ki SET id=9 WHERE id=2
SELECT id,v FROM pt_ki ORDER BY id
-- differential
-- end

-- case: partition_key_linear_metadata
-- setup: CREATE TABLE pt_lkm (id INT PRIMARY KEY) PARTITION BY LINEAR KEY(id) PARTITIONS 3
SELECT PARTITION_NAME,PARTITION_METHOD,PARTITION_EXPRESSION,PARTITION_DESCRIPTION FROM information_schema.partitions WHERE table_schema=DATABASE() AND table_name='pt_lkm' ORDER BY PARTITION_ORDINAL_POSITION
-- differential
-- end

-- case: partition_unpartitioned_metadata
-- setup: CREATE TABLE pt_plain (id INT)
SELECT PARTITION_NAME,PARTITION_ORDINAL_POSITION,PARTITION_METHOD,PARTITION_EXPRESSION,PARTITION_DESCRIPTION FROM information_schema.partitions WHERE table_schema=DATABASE() AND table_name='pt_plain'
-- differential
-- end

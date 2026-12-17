# MySQL 8.4 corpus: DDL variants, alteration, constraints, views, partitions and schemas.

-- case: create_table_like_copies_schema_and_indexes
-- setup: CREATE TABLE ddl_src (id INT PRIMARY KEY, v VARCHAR(10) DEFAULT 'x', UNIQUE KEY uq_v (v))
-- setup: CREATE TABLE ddl_dst LIKE ddl_src
-- setup: INSERT INTO ddl_src VALUES (1, 'a')
-- setup: INSERT INTO ddl_dst VALUES (2, 'b')
SELECT * FROM ddl_dst
-- differential
-- end

-- case: create_table_like_only
CREATE TABLE ddl_like_only LIKE teams
-- differential
-- end

-- case: temporary_table_shadows_permanent
-- setup: CREATE TABLE ddl_shadow (v VARCHAR(5))
-- setup: INSERT INTO ddl_shadow VALUES ('permanent')
-- setup: CREATE TEMPORARY TABLE ddl_shadow (v INT)
-- setup: INSERT INTO ddl_shadow VALUES (7)
SELECT * FROM ddl_shadow
-- differential
-- end

-- case: create_table_as_select_empty
-- setup: CREATE TABLE ddl_ctas AS SELECT id, name FROM teams WHERE 1 = 0
SELECT COUNT(*) FROM ddl_ctas
-- differential
-- end

-- case: create_table_as_select_aliases
-- setup: CREATE TABLE ddl_ctas2 AS SELECT id AS x, name AS y FROM teams WHERE id = 1
SELECT x, y FROM ddl_ctas2
-- differential
-- end

-- case: create_table_as_select_orders_by_derived_column
-- setup: CREATE TABLE ddl_ctas3 AS SELECT name, id + 1 AS n FROM people
SELECT * FROM ddl_ctas3 ORDER BY name
-- differential
-- end

-- case: create_table_as_select_names_ignore_case
-- setup: CREATE TABLE ddl_ctas4 AS SELECT id AS Mixed, name FROM teams
SELECT MIXED, NAME FROM ddl_ctas4 WHERE mixed > 1 ORDER BY mIxEd
-- differential
-- end

-- case: create_table_as_select_duplicate_name_ignores_case
-- setup?: CREATE TABLE ddl_ctas5 AS SELECT id AS a, name AS A FROM teams
SELECT COUNT(*) FROM information_schema.tables WHERE table_name = 'ddl_ctas5'
-- differential
-- end

-- case: create_table_as_select_keeps_not_null
-- setup: CREATE TABLE ddl_ctas6 AS SELECT id, name, id + 1 AS n FROM teams
INSERT INTO ddl_ctas6 (name, n) VALUES (NULL, 1)
-- differential
-- end

-- case: create_table_as_select_merges_declared_columns_by_name
-- setup: CREATE TABLE ddl_ctas7 (z INT, name VARCHAR(50)) AS SELECT name, id FROM teams
SELECT * FROM ddl_ctas7 ORDER BY id
-- differential
-- end

-- case: alter_add_column_first
-- setup: ALTER TABLE teams ADD COLUMN note VARCHAR(5) DEFAULT 'n' FIRST
SELECT * FROM teams ORDER BY id
-- differential
-- end

-- case: alter_add_column_after
-- setup: ALTER TABLE teams ADD COLUMN note VARCHAR(5) DEFAULT 'n' AFTER id
SELECT * FROM teams ORDER BY id
-- differential
-- end

-- case: alter_change_column_rename_and_type
-- setup: ALTER TABLE teams CHANGE COLUMN name title VARCHAR(100) NOT NULL
SELECT * FROM teams ORDER BY id
-- differential
-- end

-- case: alter_multi_action
-- setup: ALTER TABLE teams ADD COLUMN a INT DEFAULT 1, ADD COLUMN b VARCHAR(5) DEFAULT 'x'
SELECT * FROM teams ORDER BY id
-- differential
-- end

-- case: alter_multi_action_failure_atomic
-- setup?: ALTER TABLE teams ADD COLUMN a INT, DROP COLUMN no_such_column
SELECT * FROM teams ORDER BY id
-- differential
-- end

-- case: alter_modify_not_null_rejects_existing_null
-- setup: CREATE TABLE ddl_null (v INT)
-- setup: INSERT INTO ddl_null VALUES (NULL)
ALTER TABLE ddl_null MODIFY v INT NOT NULL
-- differential
-- end

-- case: alter_default_current_timestamp
-- setup: ALTER TABLE teams ADD COLUMN created_at DATETIME DEFAULT CURRENT_TIMESTAMP
SELECT COUNT(*) FROM teams WHERE created_at IS NOT NULL
-- differential
-- end

-- case: column_default_expression
-- setup: CREATE TABLE ddl_defexpr (id INT, v INT DEFAULT (1 + 2))
-- setup: INSERT INTO ddl_defexpr (id) VALUES (1)
SELECT * FROM ddl_defexpr
-- differential
-- end

-- case: column_on_update_current_timestamp
-- setup: CREATE TABLE ddl_ts (id INT PRIMARY KEY, v INT, at TIMESTAMP DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP)
-- setup: INSERT INTO ddl_ts VALUES (1, 1, '2024-01-01 00:00:00')
-- setup: UPDATE ddl_ts SET v = 2 WHERE id = 1
SELECT COUNT(*) FROM ddl_ts WHERE at > '2024-01-01 00:00:00'
-- differential
-- end

-- case: generated_stored_column
-- setup: CREATE TABLE ddl_gs (a INT, b INT GENERATED ALWAYS AS (a * 2) STORED)
-- setup: INSERT INTO ddl_gs (a) VALUES (3)
SELECT a, b FROM ddl_gs
-- differential
-- end

-- case: generated_virtual_column
-- setup: CREATE TABLE ddl_gv (a INT, b INT AS (a * 2) VIRTUAL)
-- setup: INSERT INTO ddl_gv (a) VALUES (4)
SELECT a, b FROM ddl_gv
-- differential
-- end

-- case: generated_column_direct_write_rejected
-- setup: CREATE TABLE ddl_gw (a INT, b INT AS (a * 2))
INSERT INTO ddl_gw (a, b) VALUES (1, 2)
-- differential
-- end

-- case: expression_index_create
-- setup: CREATE TABLE ddl_expr (a INT, b INT)
-- setup: CREATE INDEX ix_expr ON ddl_expr ((a + 1))
SELECT COUNT(*) FROM ddl_expr WHERE a + 1 = 5
-- differential
-- end

-- case: check_constraint_named_drop
-- setup: CREATE TABLE ddl_ck (a INT, CONSTRAINT ck_pos CHECK (a > 0))
-- setup: ALTER TABLE ddl_ck DROP CHECK ck_pos
INSERT INTO ddl_ck VALUES (-1)
-- differential
-- end

-- case: check_constraint_violation
-- setup: CREATE TABLE ddl_ck2 (a INT, CONSTRAINT ck_pos2 CHECK (a > 0))
INSERT INTO ddl_ck2 VALUES (-1)
-- differential
-- end

-- case: foreign_key_on_update_cascade
-- setup: CREATE TABLE ddl_parent (id INT PRIMARY KEY)
-- setup: CREATE TABLE ddl_child (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES ddl_parent(id) ON UPDATE CASCADE)
-- setup: INSERT INTO ddl_parent VALUES (1)
-- setup: INSERT INTO ddl_child VALUES (1, 1)
-- setup: UPDATE ddl_parent SET id = 2 WHERE id = 1
SELECT p FROM ddl_child
-- differential
-- end

-- case: foreign_key_on_update_set_null
-- setup: CREATE TABLE ddl_parent2 (id INT PRIMARY KEY)
-- setup: CREATE TABLE ddl_child2 (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES ddl_parent2(id) ON UPDATE SET NULL)
-- setup: INSERT INTO ddl_parent2 VALUES (1)
-- setup: INSERT INTO ddl_child2 VALUES (1, 1)
-- setup: UPDATE ddl_parent2 SET id = 2 WHERE id = 1
SELECT p FROM ddl_child2
-- differential
-- end

-- case: foreign_key_drop_required_index
-- setup: CREATE TABLE ddl_parent3 (id INT PRIMARY KEY)
-- setup: CREATE TABLE ddl_child3 (id INT PRIMARY KEY, p INT, KEY ix_p (p), CONSTRAINT fk_p3 FOREIGN KEY (p) REFERENCES ddl_parent3(id))
ALTER TABLE ddl_child3 DROP INDEX ix_p
-- differential
-- end

-- case: truncate_referenced_parent_rejected
-- setup: CREATE TABLE ddl_parent4 (id INT PRIMARY KEY)
-- setup: CREATE TABLE ddl_child4 (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES ddl_parent4(id))
TRUNCATE TABLE ddl_parent4
-- differential
-- end

-- case: create_index_prefix_descending
-- setup: CREATE TABLE ddl_ix (a VARCHAR(20), b INT, INDEX ix_ab (a(5), b DESC))
-- setup: INSERT INTO ddl_ix VALUES ('abcdef', 2), ('abcxyz', 1)
SELECT b FROM ddl_ix ORDER BY b DESC
-- differential
-- end

-- case: create_index_invisible_metadata
-- setup: CREATE TABLE ddl_inv (a INT, INDEX ix_inv (a) INVISIBLE)
SELECT INDEX_NAME, IS_VISIBLE FROM information_schema.statistics WHERE table_schema = DATABASE() AND table_name = 'ddl_inv'
-- differential
-- end

-- case: create_index_duplicate_name
-- setup: CREATE TABLE ddl_dupix (a INT)
-- setup: CREATE INDEX ix_dup ON ddl_dupix (a)
CREATE INDEX ix_dup ON ddl_dupix (a)
-- differential
-- end

-- case: rename_table_atomic_swap
-- setup: CREATE TABLE ddl_ra (id INT PRIMARY KEY)
-- setup: CREATE TABLE ddl_rb (id INT PRIMARY KEY)
-- setup: INSERT INTO ddl_ra VALUES (1)
-- setup: INSERT INTO ddl_rb VALUES (2)
-- setup: RENAME TABLE ddl_ra TO ddl_rb, ddl_rb TO ddl_ra
SELECT (SELECT id FROM ddl_ra), (SELECT id FROM ddl_rb)
-- differential
-- end

-- case: truncate_resets_auto_increment
-- setup: CREATE TABLE ddl_tr (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(5))
-- setup: INSERT INTO ddl_tr (v) VALUES ('a'), ('b')
-- setup: TRUNCATE TABLE ddl_tr
-- setup: INSERT INTO ddl_tr (v) VALUES ('c')
SELECT id, v FROM ddl_tr
-- differential
-- end

-- case: partition_range_query
-- setup: CREATE TABLE ddl_pr (id INT PRIMARY KEY, d DATE) PARTITION BY RANGE (YEAR(d)) (PARTITION p0 VALUES LESS THAN (2020), PARTITION p1 VALUES LESS THAN (2030), PARTITION pm VALUES LESS THAN MAXVALUE)
-- setup: INSERT INTO ddl_pr VALUES (1, '2019-05-01'), (2, '2024-05-01')
SELECT id FROM ddl_pr ORDER BY id
-- differential
-- end

-- case: partition_range_metadata
-- setup: CREATE TABLE ddl_prm (id INT PRIMARY KEY, d DATE) PARTITION BY RANGE (YEAR(d)) (PARTITION p0 VALUES LESS THAN (2020), PARTITION p1 VALUES LESS THAN (2030), PARTITION pm VALUES LESS THAN MAXVALUE)
SELECT PARTITION_NAME, PARTITION_METHOD, PARTITION_DESCRIPTION FROM information_schema.partitions WHERE table_schema = DATABASE() AND table_name = 'ddl_prm' ORDER BY PARTITION_ORDINAL_POSITION
-- differential
-- end

-- case: partition_list_metadata
-- setup: CREATE TABLE ddl_pl (id INT, region VARCHAR(5)) PARTITION BY LIST COLUMNS (region) (PARTITION pa VALUES IN ('a'), PARTITION pb VALUES IN ('b'))
SELECT PARTITION_NAME FROM information_schema.partitions WHERE table_schema = DATABASE() AND table_name = 'ddl_pl' ORDER BY PARTITION_ORDINAL_POSITION
-- differential
-- end

-- case: partition_hash_metadata
-- setup: CREATE TABLE ddl_ph (id INT PRIMARY KEY) PARTITION BY HASH (id) PARTITIONS 4
SELECT COUNT(*) FROM information_schema.partitions WHERE table_schema = DATABASE() AND table_name = 'ddl_ph'
-- differential
-- end

-- case: view_algorithm_merge
-- setup: CREATE ALGORITHM=MERGE VIEW ddl_vm AS SELECT id, name FROM teams WHERE id < 3
SELECT * FROM ddl_vm ORDER BY id
-- differential
-- end

-- case: view_definer_current_user
-- setup: CREATE DEFINER=CURRENT_USER SQL SECURITY DEFINER VIEW ddl_vd AS SELECT id FROM teams
SELECT * FROM ddl_vd ORDER BY id
-- differential
-- end

-- case: view_sql_security_invoker
-- setup: CREATE SQL SECURITY INVOKER VIEW ddl_vi AS SELECT id FROM teams
SELECT * FROM ddl_vi ORDER BY id
-- differential
-- end

-- case: view_with_check_option_rejects
-- setup: CREATE VIEW ddl_vc AS SELECT id, name FROM teams WHERE id > 0 WITH CASCADED CHECK OPTION
INSERT INTO ddl_vc VALUES (-1, 'Bad')
-- differential
-- end

-- case: view_updatable_insert
-- setup: CREATE VIEW ddl_vu AS SELECT id, name FROM teams
INSERT INTO ddl_vu VALUES (90, 'ViaView')
-- differential
-- end

-- case: view_invalidated_by_dropped_base
-- setup: CREATE TABLE ddl_base (id INT)
-- setup: CREATE VIEW ddl_vb AS SELECT id FROM ddl_base
-- setup: DROP TABLE ddl_base
SELECT * FROM ddl_vb
-- differential
-- end

-- case: view_cross_database_reference
-- setup: CREATE DATABASE IF NOT EXISTS extra
-- setup: CREATE VIEW extra.ddl_vx AS SELECT id FROM corpus.teams
SELECT COUNT(*) FROM extra.ddl_vx
-- differential
-- end

-- case: schema_create_and_drop_empty
-- setup: CREATE DATABASE ddl_db
DROP DATABASE ddl_db
-- differential
-- end

-- case: schema_drop_nonempty_refused
-- setup: CREATE DATABASE ddl_db2
-- setup: CREATE TABLE ddl_db2.t (a INT)
DROP DATABASE ddl_db2
-- differential
-- end

-- case: schema_drop_missing
DROP DATABASE no_such_schema
-- differential
-- end

-- case: schema_create_existing
-- setup: CREATE DATABASE extra
CREATE DATABASE extra
-- differential
-- end

-- case: schema_show_databases_like
SHOW DATABASES LIKE 'corp%'
-- differential
-- end

-- case: show_create_table_ddl
-- setup: CREATE TABLE ddl_show (id INT PRIMARY KEY, v VARCHAR(5) DEFAULT 'x', KEY ix_v (v))
SHOW CREATE TABLE ddl_show
-- differential
-- end

-- case: show_create_table_missing
SHOW CREATE TABLE no_such_table
-- differential
-- end

-- case: sequence_ddl_not_mysql_syntax
CREATE SEQUENCE ddl_seq_nope
-- differential
-- end

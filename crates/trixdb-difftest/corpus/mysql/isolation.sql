# MySQL 8.4 corpus: transaction control, read views and row locks between two sessions.

-- case: rr_plain_read_keeps_view
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
-- concurrent: UPDATE iso_t SET v = 99 WHERE id = 1
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rr_view_starts_at_first_read_not_begin
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rr_consistent_snapshot_starts_at_begin
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION WITH CONSISTENT SNAPSHOT
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rr_tableless_select_takes_no_view
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT 1
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rr_view_covers_other_tables
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT COUNT(*) FROM teams
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rr_locking_read_sees_current
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
SELECT id, v FROM iso_t ORDER BY id FOR UPDATE
-- differential
-- end

-- case: rr_plain_read_after_locking_read_keeps_view
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
-- setup: SELECT id, v FROM iso_t ORDER BY id FOR UPDATE
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rr_update_acts_on_current_rows
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: UPDATE iso_t SET v = v + 1 WHERE id = 1
-- setup: UPDATE iso_t SET v = v * 2 WHERE id = 1
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rr_update_reaches_rows_it_cannot_see
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
UPDATE iso_t SET v = 0 WHERE id = 3
-- differential
-- end

-- case: rr_updated_phantom_becomes_visible
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30), (4, 40)
-- setup: UPDATE iso_t SET v = 0 WHERE id = 3
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rr_insert_conflicts_with_unseen_row
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
INSERT INTO iso_t VALUES (3, 31)
-- differential
-- end

-- case: rr_delete_unseen_then_reinsert
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
-- setup: DELETE FROM iso_t WHERE id = 3
-- setup: INSERT INTO iso_t VALUES (3, 33)
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rr_row_deleted_elsewhere_still_read
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: DELETE FROM iso_t WHERE id = 2
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rr_insert_select_reads_current
-- setup: CREATE TABLE iso_c (id INT, v INT)
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
-- setup: INSERT INTO iso_c SELECT id, v FROM iso_t
SELECT id, v FROM iso_c ORDER BY id
-- differential
-- end

-- case: rr_view_ends_with_transaction
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
-- setup: COMMIT
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rr_chain_takes_new_view
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
-- setup: COMMIT AND CHAIN
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rr_autocommit_off_keeps_view
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: SET autocommit = 0
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rr_rollback_to_savepoint_keeps_view
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- setup: SAVEPOINT a
-- setup: UPDATE iso_t SET v = 0 WHERE id = 1
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
-- setup: ROLLBACK TO a
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rc_plain_read_sees_commits
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rc_next_transaction_only
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: SET TRANSACTION ISOLATION LEVEL READ COMMITTED
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: rc_next_transaction_only_then_default
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: SET TRANSACTION ISOLATION LEVEL READ COMMITTED
-- setup: START TRANSACTION
-- setup: COMMIT
-- setup: START TRANSACTION
-- setup: SELECT id, v FROM iso_t ORDER BY id
-- concurrent: INSERT INTO iso_t VALUES (3, 30)
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: level_change_inside_transaction
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
SET TRANSACTION ISOLATION LEVEL READ COMMITTED
-- differential
-- end

-- case: session_level_reported
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED
SELECT @@transaction_isolation
-- differential
-- end

-- case: read_only_refuses_write
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION READ ONLY
INSERT INTO iso_t VALUES (3, 30)
-- differential
-- end

-- case: session_read_only_refuses_autocommit_write
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: SET SESSION TRANSACTION READ ONLY
INSERT INTO iso_t VALUES (3, 30)
-- differential
-- end

-- case: read_write_overrides_session_read_only
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: SET SESSION TRANSACTION READ ONLY
-- setup: START TRANSACTION READ WRITE
INSERT INTO iso_t VALUES (3, 30)
-- differential
-- end

-- case: chain_keeps_read_only
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION READ ONLY
-- setup: COMMIT AND CHAIN
INSERT INTO iso_t VALUES (3, 30)
-- differential
-- end

-- case: rollback_chain_discards_and_continues
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: INSERT INTO iso_t VALUES (3, 30)
-- setup: ROLLBACK AND CHAIN
-- setup: INSERT INTO iso_t VALUES (4, 40)
-- setup: ROLLBACK
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: begin_commits_open_work
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: INSERT INTO iso_t VALUES (3, 30)
-- setup: START TRANSACTION
-- setup: ROLLBACK
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: ddl_commits_open_work
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: INSERT INTO iso_t VALUES (3, 30)
-- setup: CREATE TABLE iso_d (a INT)
-- setup: ROLLBACK
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: autocommit_on_commits_open_work
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: SET autocommit = 0
-- setup: INSERT INTO iso_t VALUES (3, 30)
-- setup: SET autocommit = 1
-- setup: ROLLBACK
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: savepoint_reused_name_moves
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SAVEPOINT a
-- setup: INSERT INTO iso_t VALUES (3, 30)
-- setup: SAVEPOINT A
-- setup: INSERT INTO iso_t VALUES (4, 40)
-- setup: ROLLBACK TO a
-- setup: COMMIT
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: savepoint_missing
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
ROLLBACK TO SAVEPOINT nope
-- differential
-- end

-- case: savepoint_released_twice
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: START TRANSACTION
-- setup: SAVEPOINT a
-- setup: RELEASE SAVEPOINT a
RELEASE SAVEPOINT a
-- differential
-- end

-- case: savepoint_outside_transaction
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- setup: SAVEPOINT a
ROLLBACK TO a
-- differential
-- end

-- case: commit_chain_release_refused
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
COMMIT AND CHAIN RELEASE
-- differential
-- end

-- case: row_lock_blocks_update
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- hold: UPDATE iso_t SET v = 1 WHERE id = 1
-- setup: SET SESSION innodb_lock_wait_timeout = 1
UPDATE iso_t SET v = 2 WHERE id = 1
-- differential
-- end

-- case: row_lock_leaves_other_rows
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- hold: UPDATE iso_t SET v = 1 WHERE id = 1
-- setup: SET SESSION innodb_lock_wait_timeout = 1
UPDATE iso_t SET v = 2 WHERE id = 2
-- differential
-- end

-- case: plain_read_ignores_locks
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- hold: UPDATE iso_t SET v = 1 WHERE id = 1
SELECT id, v FROM iso_t ORDER BY id
-- differential
-- end

-- case: nowait_on_locked_row
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- hold: SELECT * FROM iso_t WHERE id = 1 FOR UPDATE
-- setup: START TRANSACTION
SELECT * FROM iso_t WHERE id = 1 FOR UPDATE NOWAIT
-- differential
-- end

-- case: skip_locked
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- hold: SELECT * FROM iso_t WHERE id = 1 FOR UPDATE
-- setup: START TRANSACTION
SELECT id, v FROM iso_t ORDER BY id FOR UPDATE SKIP LOCKED
-- differential
-- end

-- case: timeout_keeps_transaction
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- hold: UPDATE iso_t SET v = 1 WHERE id = 1
-- setup: SET SESSION innodb_lock_wait_timeout = 1
-- setup: START TRANSACTION
-- setup: INSERT INTO iso_t VALUES (9, 90)
-- setup?: UPDATE iso_t SET v = 2 WHERE id = 1
SELECT id FROM iso_t ORDER BY id
-- differential
-- end

-- case: shared_locks_coexist
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- hold: SELECT * FROM iso_t WHERE id = 1 FOR SHARE
-- setup: SET SESSION innodb_lock_wait_timeout = 1
-- setup: START TRANSACTION
SELECT * FROM iso_t WHERE id = 1 FOR SHARE
-- differential
-- end

-- case: shared_lock_blocks_writer
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- hold: SELECT * FROM iso_t WHERE id = 1 FOR SHARE
-- setup: SET SESSION innodb_lock_wait_timeout = 1
UPDATE iso_t SET v = 2 WHERE id = 1
-- differential
-- end

-- case: gap_lock_blocks_insert_in_range
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- hold: SELECT * FROM iso_t WHERE id BETWEEN 2 AND 5 FOR UPDATE
-- setup: SET SESSION innodb_lock_wait_timeout = 1
INSERT INTO iso_t VALUES (3, 30)
-- differential
-- end

-- case: gap_lock_leaves_rows_outside
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- hold: SELECT * FROM iso_t WHERE id = 2 FOR UPDATE
-- setup: SET SESSION innodb_lock_wait_timeout = 1
INSERT INTO iso_t VALUES (3, 30)
-- differential
-- end

-- case: gap_lock_on_missing_key
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- hold: SELECT * FROM iso_t WHERE id = 3 FOR UPDATE
-- setup: SET SESSION innodb_lock_wait_timeout = 1
INSERT INTO iso_t VALUES (4, 40)
-- differential
-- end

-- case: duplicate_insert_waits_for_holder
-- setup: CREATE TABLE iso_t (id INT PRIMARY KEY, v INT, KEY k (v))
-- setup: INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)
-- hold: INSERT INTO iso_t VALUES (3, 30)
-- setup: SET SESSION innodb_lock_wait_timeout = 1
INSERT INTO iso_t VALUES (3, 31)
-- differential
-- end

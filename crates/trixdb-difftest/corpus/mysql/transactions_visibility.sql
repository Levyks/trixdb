# MySQL 8.4 corpus: transaction lifecycle, isolation visibility and locking reads.

-- case: uncommitted_write_visible_in_own_txn
-- setup: START TRANSACTION
-- setup: INSERT INTO teams VALUES (99, 'Pending')
SELECT COUNT(*) FROM teams WHERE id = 99
-- differential
-- end

-- case: uncommitted_write_invisible_to_independent_session
-- setup: START TRANSACTION
-- setup: INSERT INTO teams VALUES (99, 'Pending')
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: repeatable_read_consistent_snapshot_after_concurrent_insert
-- setup: START TRANSACTION
-- setup: SELECT COUNT(*) FROM teams
-- concurrent: INSERT INTO teams (id, name) VALUES (50, 'Concurrent')
SELECT COUNT(*) FROM teams WHERE id = 50
-- differential
-- end

-- case: read_committed_sees_concurrent_insert
-- setup: SET TRANSACTION ISOLATION LEVEL READ COMMITTED
-- setup: START TRANSACTION
-- setup: SELECT COUNT(*) FROM teams
-- concurrent: INSERT INTO teams (id, name) VALUES (50, 'Concurrent')
SELECT COUNT(*) FROM teams WHERE id = 50
-- differential
-- end

-- case: repeatable_read_for_update_current_read
-- setup: START TRANSACTION
-- setup: SELECT COUNT(*) FROM teams
-- concurrent: INSERT INTO teams (id, name) VALUES (50, 'Concurrent')
SELECT COUNT(*) FROM teams WHERE id = 50 FOR UPDATE
-- differential
-- end

-- case: repeatable_read_update_current_read
-- setup: START TRANSACTION
-- setup: SELECT COUNT(*) FROM teams
-- concurrent: INSERT INTO teams (id, name) VALUES (50, 'Concurrent')
UPDATE teams SET name = 'Updated' WHERE id = 50
-- differential
-- end

-- case: repeatable_read_ignores_concurrent_update
-- setup: START TRANSACTION
-- setup: SELECT COUNT(*) FROM teams
-- concurrent: UPDATE people SET name = 'Concurrent' WHERE id = 1
SELECT name FROM people WHERE id = 1
-- differential
-- end

-- case: read_committed_sees_concurrent_update
-- setup: SET TRANSACTION ISOLATION LEVEL READ COMMITTED
-- setup: START TRANSACTION
-- setup: SELECT COUNT(*) FROM teams
-- concurrent: UPDATE people SET name = 'Concurrent' WHERE id = 1
SELECT name FROM people WHERE id = 1
-- differential
-- end

-- case: repeatable_read_ignores_concurrent_delete
-- setup: START TRANSACTION
-- setup: SELECT COUNT(*) FROM people
-- concurrent: DELETE FROM people WHERE id = 4
SELECT COUNT(*) FROM people WHERE id = 4
-- differential
-- end

-- case: read_committed_sees_concurrent_delete
-- setup: SET TRANSACTION ISOLATION LEVEL READ COMMITTED
-- setup: START TRANSACTION
-- setup: SELECT COUNT(*) FROM people
-- concurrent: DELETE FROM people WHERE id = 4
SELECT COUNT(*) FROM people WHERE id = 4
-- differential
-- end

-- case: set_transaction_read_uncommitted
-- setup: SET TRANSACTION ISOLATION LEVEL READ UNCOMMITTED
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: set_transaction_serializable
-- setup: SET TRANSACTION ISOLATION LEVEL SERIALIZABLE
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: set_transaction_repeatable_read
-- setup: SET TRANSACTION ISOLATION LEVEL REPEATABLE READ
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: start_transaction_read_only_rejects_write
-- setup: SET TRANSACTION READ ONLY
-- setup: START TRANSACTION
INSERT INTO teams VALUES (90, 'ReadOnly')
-- differential
-- end

-- case: start_transaction_read_only_allows_read
-- setup: SET TRANSACTION READ ONLY
-- setup: START TRANSACTION
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: start_transaction_read_write
-- setup: START TRANSACTION READ WRITE
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: start_transaction_consistent_snapshot
-- setup: START TRANSACTION WITH CONSISTENT SNAPSHOT
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: savepoint_release_then_rollback
-- setup: START TRANSACTION
-- setup: INSERT INTO teams VALUES (90, 'Before')
-- setup: SAVEPOINT s1
-- setup: INSERT INTO teams VALUES (91, 'After')
-- setup: RELEASE SAVEPOINT s1
-- setup: ROLLBACK
SELECT COUNT(*) FROM teams
-- differential
-- end

-- case: savepoint_rollback_to_missing
-- setup: START TRANSACTION
ROLLBACK TO SAVEPOINT no_such_savepoint
-- differential
-- end

-- case: savepoint_outside_transaction_autocommit
-- setup: SET autocommit = 1
SAVEPOINT s_auto
-- differential
-- end

-- case: autocommit_zero_keeps_own_changes
-- setup: SET autocommit = 0
-- setup: INSERT INTO teams VALUES (90, 'Pending')
SELECT COUNT(*) FROM teams WHERE id = 90
-- differential
-- end

-- case: autocommit_one_commits_pending_work
-- setup: SET autocommit = 0
-- setup: INSERT INTO teams VALUES (90, 'Pending')
-- setup: SET autocommit = 1
SELECT COUNT(*) FROM teams WHERE id = 90
-- differential
-- end

-- case: autocommit_scoped_session_semantics
-- setup: SET @@session.autocommit = 0
-- setup: INSERT INTO teams VALUES (90, 'ScopedPending')
-- setup: ROLLBACK
SELECT COUNT(*) FROM teams WHERE id = 90
-- differential
-- end

-- case: autocommit_reassign_same_value
-- setup: SET autocommit = 1
-- setup: SET autocommit = 1
SELECT @@autocommit
-- differential
-- end

-- case: autocommit_invalid_value_rejected
SET autocommit = 'maybe'
-- differential
-- end

-- case: ddl_implicitly_commits_pending_work
-- setup: START TRANSACTION
-- setup: INSERT INTO teams VALUES (90, 'ImplicitCommit')
-- setup: CREATE TABLE dd_imp (x INT)
-- setup: ROLLBACK
SELECT COUNT(*) FROM teams WHERE id = 90
-- differential
-- end

-- case: temporary_table_ddl_does_not_commit
-- setup: START TRANSACTION
-- setup: INSERT INTO teams VALUES (90, 'TempNoCommit')
-- setup: CREATE TEMPORARY TABLE tmp_nc (x INT)
-- setup: ROLLBACK
SELECT COUNT(*) FROM teams WHERE id = 90
-- differential
-- end

-- case: lock_tables_read
LOCK TABLES teams READ
-- differential
-- end

-- case: unlock_tables_noop
UNLOCK TABLES
-- differential
-- end

-- case: xa_rollback_unknown_xid
XA ROLLBACK 'trixdb_unknown_xid'
-- differential
-- end

-- case: for_update_nowait_basic
SELECT name FROM people WHERE id = 1 FOR UPDATE NOWAIT
-- differential
-- end

-- case: for_update_skip_locked_basic
SELECT name FROM people WHERE id = 1 FOR UPDATE SKIP LOCKED
-- differential
-- end

-- case: for_share_basic
SELECT name FROM people WHERE id = 1 FOR SHARE
-- differential
-- end

-- case: for_update_missing_row
SELECT name FROM people WHERE id = 999 FOR UPDATE
-- differential
-- end

-- case: transaction_control_rollback_no_active_txn
ROLLBACK
-- differential
-- end

-- case: transaction_control_commit_no_active_txn
COMMIT
-- differential
-- end

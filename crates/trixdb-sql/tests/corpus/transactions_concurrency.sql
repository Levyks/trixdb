# ported-from: sybil/tests/corpus/transactions_concurrency.sql
# port-note: fixture/setup/teardown scaffolding has been mechanically converted from PostgreSQL spelling to Oracle dialect where required.
# Oracle's transaction model, seen from two sessions.
#
# Oracle gives statement-level read consistency (READ COMMITTED): each
# statement sees what was committed before it started, even inside an open
# transaction. `-- concurrent:` runs on a second, autocommitting session.


-- case: committed_row_visible_to_next_statement
# source: sybil:transactions_concurrency::committed_row_visible_to_next_statement
# port-note: concurrent-needs-second-session
# A session that has read once (a transaction is open) still sees another
# session's later commit on its next statement — it must not be pinned to the
# snapshot of its first read.
-- setup: CREATE TABLE cc_vis (n NUMBER)
-- setup: SELECT COUNT(*) FROM cc_vis
-- concurrent: INSERT INTO corpus.cc_vis VALUES (1)
-- teardown: DROP TABLE cc_vis
SELECT COUNT(*) FROM cc_vis
-- expect:
1
-- end


-- case: committed_row_visible_after_own_uncommitted_write
# source: sybil:transactions_concurrency::committed_row_visible_after_own_uncommitted_write
# port-note: concurrent-needs-second-session
-- setup: CREATE TABLE cc_vis2 (n NUMBER)
-- setup: INSERT INTO cc_vis2 VALUES (1)
-- concurrent: INSERT INTO corpus.cc_vis2 VALUES (2)
-- teardown: DROP TABLE cc_vis2
SELECT COUNT(*) FROM cc_vis2
-- expect:
2
-- end


-- case: serializable_transaction_reads_its_snapshot
# source: sybil:transactions_concurrency::serializable_transaction_reads_its_snapshot
# port-note: concurrent-needs-second-session
# Oracle SERIALIZABLE is a transaction-level snapshot: later commits by other
# sessions stay invisible until this transaction ends.
-- setup: CREATE TABLE cc_ser (n NUMBER)
-- setup: SET TRANSACTION ISOLATION LEVEL SERIALIZABLE
-- setup: SELECT COUNT(*) FROM cc_ser
-- concurrent: INSERT INTO corpus.cc_ser VALUES (1)
-- teardown: DROP TABLE cc_ser
SELECT COUNT(*) FROM cc_ser
-- expect:
0
-- end


-- case: set_transaction_after_dml_is_rejected
# source: sybil:transactions_concurrency::set_transaction_after_dml_is_rejected
-- setup: CREATE TABLE cc_st (n NUMBER)
-- setup: INSERT INTO cc_st VALUES (1)
-- teardown: DROP TABLE cc_st
SET TRANSACTION READ ONLY
-- error: ORA-01453
-- end


-- case: read_only_transaction_rejects_writes
# source: sybil:transactions_concurrency::read_only_transaction_rejects_writes
-- setup: CREATE TABLE cc_ro (n NUMBER)
-- setup: SET TRANSACTION READ ONLY
-- teardown: DROP TABLE cc_ro
INSERT INTO cc_ro VALUES (1)
-- error: ORA-
-- end


-- case: alter_session_survives_rollback
# source: sybil:transactions_concurrency::alter_session_survives_rollback
# ALTER SESSION is not transactional in Oracle.
-- setup: ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'
-- setup: ROLLBACK
SELECT value FROM nls_session_parameters WHERE parameter = 'NLS_DATE_FORMAT'
-- expect:
YYYY-MM-DD
-- end

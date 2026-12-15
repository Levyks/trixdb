# ported-from: sybil/tests/corpus/triggers.sql
# port-note: fixture/setup/teardown scaffolding has been mechanically converted from PostgreSQL spelling to Oracle dialect where required.
# CREATE TRIGGER. Oracle row triggers with :NEW / :OLD lower to a PostgreSQL
# trigger function plus CREATE OR REPLACE TRIGGER. Simple bodies (column
# assignment, INSERT into an audit table, RAISE) are covered; full PL/SQL
# trigger bodies are not.

-- fixture: CREATE TABLE trg_people (id NUMBER, name VARCHAR2(255), team_id NUMBER)
-- fixture: TRUNCATE trg_people
-- fixture: CREATE TABLE trg_audit (op VARCHAR2(255))
-- fixture: TRUNCATE trg_audit


-- case: before_insert_row_trigger_modifies_new
# source: sybil:triggers::before_insert_row_trigger_modifies_new
-- setup: CREATE OR REPLACE TRIGGER trg_upper BEFORE INSERT ON trg_people FOR EACH ROW BEGIN :NEW.name := UPPER(:NEW.name); END;
-- setup: INSERT INTO trg_people (id, name) VALUES (1, 'alice')
-- teardown: DROP TRIGGER trg_upper
-- teardown: DELETE FROM trg_people
SELECT name FROM trg_people WHERE id = 1
-- expect:
ALICE
-- end


-- case: after_insert_trigger_writes_audit_row
# source: sybil:triggers::after_insert_trigger_writes_audit_row
-- setup: CREATE OR REPLACE TRIGGER trg_aud AFTER INSERT ON trg_people FOR EACH ROW BEGIN INSERT INTO trg_audit (op) VALUES ('inserted'); END;
-- setup: INSERT INTO trg_people (id, name) VALUES (2, 'bob')
-- teardown: DROP TRIGGER trg_aud
-- teardown: DELETE FROM trg_people
-- teardown: DELETE FROM trg_audit
SELECT op FROM trg_audit
-- expect:
inserted
-- end


-- case: before_update_trigger_with_when_clause
# source: sybil:triggers::before_update_trigger_with_when_clause
-- setup: INSERT INTO trg_people (id, name, team_id) VALUES (3, 'carl', 7)
-- setup: CREATE OR REPLACE TRIGGER trg_guard BEFORE UPDATE ON trg_people FOR EACH ROW WHEN (OLD.team_id IS NOT NULL) BEGIN :NEW.team_id := OLD.team_id; END;
-- setup: UPDATE trg_people SET team_id = 99 WHERE id = 3
-- teardown: DROP TRIGGER trg_guard
-- teardown: DELETE FROM trg_people
SELECT team_id FROM trg_people WHERE id = 3
-- expect:
7
-- end


-- case: raise_application_error_in_trigger_blocks_dml
# source: sybil:triggers::raise_application_error_in_trigger_blocks_dml
-- setup: CREATE OR REPLACE TRIGGER trg_no_del BEFORE DELETE ON trg_people FOR EACH ROW BEGIN RAISE_APPLICATION_ERROR(-20001, 'deletes disabled'); END;
-- setup: INSERT INTO trg_people (id, name) VALUES (4, 'dora')
-- teardown: DROP TRIGGER trg_no_del
-- teardown: DELETE FROM trg_people
DELETE FROM trg_people WHERE id = 4
-- error: deletes disabled
-- end


-- case: trigger_referencing_clause_custom_alias
# source: sybil:triggers::trigger_referencing_clause_custom_alias
-- setup: CREATE OR REPLACE TRIGGER trg_ref BEFORE INSERT ON trg_people REFERENCING NEW AS n FOR EACH ROW BEGIN :n.name := UPPER(:n.name); END;
-- setup: INSERT INTO trg_people (id, name) VALUES (5, 'eve')
-- teardown: DROP TRIGGER trg_ref
-- teardown: DELETE FROM trg_people
SELECT name FROM trg_people WHERE id = 5
-- expect:
EVE
-- end


-- case: trigger_body_with_if_statement
# source: sybil:triggers::trigger_body_with_if_statement
-- setup: CREATE OR REPLACE TRIGGER trg_if BEFORE INSERT ON trg_people FOR EACH ROW BEGIN IF :NEW.team_id IS NULL THEN :NEW.team_id := 0; END IF; END;
-- setup: INSERT INTO trg_people (id, name) VALUES (6, 'fin')
-- teardown: DROP TRIGGER trg_if
-- teardown: DELETE FROM trg_people
SELECT team_id FROM trg_people WHERE id = 6
-- expect:
0
-- end


-- case: instead_of_trigger_on_view_redirects_insert
# source: sybil:triggers::instead_of_trigger_on_view_redirects_insert
# known-gap (mariadb): tracked in expected-failures.mariadb — MariaDB has no INSTEAD OF triggers
-- setup: CREATE TABLE trg_base (id NUMBER, name VARCHAR2(255))
-- setup: CREATE VIEW trg_v AS SELECT id, name FROM trg_base
-- setup: CREATE OR REPLACE TRIGGER trg_io INSTEAD OF INSERT ON trg_v FOR EACH ROW BEGIN INSERT INTO trg_base (id, name) VALUES (:NEW.id, UPPER(:NEW.name)); END;
-- setup: INSERT INTO trg_v (id, name) VALUES (1, 'ada')
-- teardown: DROP VIEW trg_v
-- teardown: DROP TABLE trg_base
SELECT name FROM trg_base WHERE id = 1
-- expect:
ADA
-- end


-- case: before_insert_trigger_multi_event
# source: sybil:triggers::before_insert_trigger_multi_event
-- setup: CREATE TABLE trg_multi_people (id NUMBER, name VARCHAR2(255))
-- setup: CREATE OR REPLACE TRIGGER trg_multi BEFORE INSERT OR UPDATE ON trg_multi_people FOR EACH ROW BEGIN :NEW.name := TRIM(:NEW.name); END;
-- setup: INSERT INTO trg_multi_people (id, name) VALUES (10, '  spaced  ')
-- teardown: DROP TRIGGER trg_multi
-- teardown: DROP TABLE trg_multi_people
SELECT name FROM trg_multi_people WHERE id = 10
-- expect:
spaced
-- end

# ported-from: sybil/tests/corpus/schemas.sql
# port-note: fixture/setup/teardown scaffolding has been mechanically converted from PostgreSQL spelling to Oracle dialect where required.
# Schema == user. Every dbSaci user owns a PostgreSQL schema of its own name;
# unqualified DDL/DML lands there, other schemas are reached by qualifying
# (`hr.emp`) or `ALTER SESSION SET CURRENT_SCHEMA`, and `public` is the shared
# fallback on the search_path. The corpus connects as user `corpus`, so its
# schema is CORPUS.

# Fixtures run on a direct PostgreSQL connection (no translation): another
# user's schema, and a shared object in `public`.
-- fixture: CREATE USER corpus_hr IDENTIFIED BY corpus_hr
-- fixture: GRANT CREATE SESSION, CREATE TABLE, UNLIMITED TABLESPACE TO corpus_hr
-- fixture: CREATE TABLE corpus_hr.regions (region_id NUMBER PRIMARY KEY, region_name VARCHAR2(255))
-- fixture: TRUNCATE corpus_hr.regions
-- fixture: INSERT INTO corpus_hr.regions VALUES (1, 'Europe')
-- fixture: INSERT INTO corpus_hr.regions VALUES (2, 'Americas')
-- fixture: INSERT INTO corpus_hr.regions VALUES (3, 'Asia')
-- fixture: GRANT SELECT ON corpus_hr.regions TO corpus
# port-note: PostgreSQL public-schema fixture omitted; dependent public-schema cases are excluded because Oracle PUBLIC is not a user schema.


-- case: session_schema_is_the_connected_user
# source: sybil:schemas::session_schema_is_the_connected_user
SELECT sys_context('USERENV', 'CURRENT_SCHEMA') FROM dual
-- expect:
CORPUS
-- end


-- case: all_users_lists_the_connected_user
# source: sybil:schemas::all_users_lists_the_connected_user
SELECT COUNT(*) FROM sys.all_users WHERE username = 'CORPUS'
-- expect:
1
-- end


-- case: table_created_in_session_is_owned_by_the_user
# source: sybil:schemas::table_created_in_session_is_owned_by_the_user
-- setup: CREATE TABLE schema_probe (id NUMBER)
SELECT owner FROM all_tables WHERE table_name = 'SCHEMA_PROBE'
-- expect:
CORPUS
-- end


-- case: table_created_in_session_is_not_in_public
# source: sybil:schemas::table_created_in_session_is_not_in_public
-- setup: CREATE TABLE schema_probe_pub (id NUMBER)
SELECT COUNT(*) FROM all_tables WHERE table_name = 'SCHEMA_PROBE_PUB' AND owner = 'PUBLIC'
-- expect:
0
-- end


-- case: user_tables_shows_only_the_users_own
# source: sybil:schemas::user_tables_shows_only_the_users_own
-- setup: CREATE TABLE mine_only (id NUMBER)
SELECT COUNT(*) FROM user_tables WHERE table_name = 'MINE_ONLY'
-- expect:
1
-- end


-- case: another_schema_is_visible_in_all_tables
# source: sybil:schemas::another_schema_is_visible_in_all_tables
SELECT owner, table_name FROM all_tables WHERE owner = 'CORPUS_HR'
-- expect:
CORPUS_HR | REGIONS
-- end


-- case: cross_schema_qualified_read
# source: sybil:schemas::cross_schema_qualified_read
SELECT region_name FROM corpus_hr.regions ORDER BY region_id
-- expect:
Europe
Americas
Asia
-- end




-- case: alter_session_current_schema_redirects_unqualified_names
# source: sybil:schemas::alter_session_current_schema_redirects_unqualified_names
-- setup: ALTER SESSION SET CURRENT_SCHEMA = corpus_hr
SELECT COUNT(*) FROM regions
-- expect:
3
-- end


-- case: get_ddl_resolves_in_the_user_schema
# source: sybil:schemas::get_ddl_resolves_in_the_user_schema
# adaptation: Corrected DBMS_METADATA.GET_DDL substring assertion to allow Oracle's quoted owner/object names.
# The DDL names the table in the user's schema (identifier case is the
# backend's: compare case-insensitively).
-- setup: CREATE TABLE ddl_probe (id NUMBER PRIMARY KEY, label VARCHAR2(20))
SELECT CASE WHEN UPPER(dbms_metadata.get_ddl('TABLE', 'DDL_PROBE', 'CORPUS')) LIKE '%"CORPUS"."DDL_PROBE"%'
            THEN 'ok' ELSE 'miss' END FROM dual
-- expect:
ok
-- end

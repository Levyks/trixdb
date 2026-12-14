# Ported from dbsaci tests/corpus/schemas.sql by review/oracle/tools/port_corpus.py.


-- case: session_schema_is_the_connected_user
-- source: schemas::session_schema_is_the_connected_user
SELECT sys_context('USERENV', 'CURRENT_SCHEMA') FROM dual
-- expect:
CORPUS
-- end

-- case: all_users_lists_the_connected_user
-- source: schemas::all_users_lists_the_connected_user
SELECT COUNT(*) FROM sys.all_users WHERE username = 'CORPUS'
-- expect:
1
-- end

-- case: table_created_in_session_is_owned_by_the_user
-- source: schemas::table_created_in_session_is_owned_by_the_user
-- setup: CREATE TABLE schema_probe (id NUMBER)
SELECT owner FROM all_tables WHERE table_name = 'SCHEMA_PROBE'
-- expect:
CORPUS
-- end

-- case: table_created_in_session_is_not_in_public
-- source: schemas::table_created_in_session_is_not_in_public
-- setup: CREATE TABLE schema_probe_pub (id NUMBER)
SELECT COUNT(*) FROM all_tables WHERE table_name = 'SCHEMA_PROBE_PUB' AND owner = 'PUBLIC'
-- expect:
0
-- end

-- case: user_tables_shows_only_the_users_own
-- source: schemas::user_tables_shows_only_the_users_own
-- setup: CREATE TABLE mine_only (id NUMBER)
SELECT COUNT(*) FROM user_tables WHERE table_name = 'MINE_ONLY'
-- expect:
1
-- end

-- case: get_ddl_resolves_in_the_user_schema
-- source: schemas::get_ddl_resolves_in_the_user_schema
# The DDL names the table in the user's schema (identifier case is the
# backend's: compare case-insensitively).
-- setup: CREATE TABLE ddl_probe (id NUMBER PRIMARY KEY, label VARCHAR2(20))
SELECT CASE WHEN UPPER(dbms_metadata.get_ddl('TABLE', 'DDL_PROBE', 'CORPUS')) LIKE '%"CORPUS"."DDL_PROBE"%'
            THEN 'ok' ELSE 'miss' END FROM dual
-- expect:
ok
-- end

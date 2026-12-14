# Ported from dbsaci tests/corpus/mariadb_oracle_mode.sql by review/oracle/tools/port_corpus.py.


-- case: oracle_package_function
-- source: mariadb_oracle_mode::oracle_package_function
-- setup: CREATE OR REPLACE PACKAGE dbsaci_pkg AS FUNCTION answer RETURN NUMBER; END;
-- setup: CREATE OR REPLACE PACKAGE BODY dbsaci_pkg AS FUNCTION answer RETURN NUMBER AS BEGIN RETURN 42; END; END;
SELECT dbsaci_pkg.answer() FROM DUAL
-- expect:
42
-- end

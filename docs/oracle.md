# Oracle

TrixDB follows Oracle 11g and 23 Free: their SQL, PL/SQL, the data dictionary, `ORA-` errors, and the TNS protocol that Oracle's drivers speak.

## What works

- **Queries.** `CONNECT BY`, `(+)` joins, `ROWNUM`, `FETCH FIRST`, analytic functions, `KEEP`, `LISTAGG`, `PIVOT`, `WITH`.
- **Writes.** `MERGE`, `INSERT ALL`, `RETURNING INTO`.
- **Tables.** Sequences, identity columns, global temporary tables, synonyms, materialized views, function-based indexes, [interval partitions](partitions.md).
- **PL/SQL.** Blocks, procedures, functions, packages, triggers, collections, `BULK COLLECT`, `FORALL`, dynamic SQL, exceptions, `DBMS_OUTPUT`.
- **Dictionary.** `USER_`, `ALL_` and `DBA_` views of tables, columns, constraints, indexes, partitions and source.

```sql oracle
CREATE TABLE staff (id NUMBER PRIMARY KEY, name VARCHAR2(40), boss NUMBER);
INSERT INTO staff VALUES (1, 'Marta', NULL);
INSERT INTO staff VALUES (2, 'Ivo', 1);
INSERT INTO staff VALUES (3, 'Omar', 2);
COMMIT;

SELECT LPAD(' ', 2 * (LEVEL - 1)) || name AS who, SYS_CONNECT_BY_PATH(name, '/') AS path
FROM staff
START WITH boss IS NULL
CONNECT BY PRIOR id = boss;
```

## PL/SQL

In the playground, as in SQL*Plus, a line with only `/` ends a block. A driver sends each block by itself, without the slash.

```sql oracle
CREATE TABLE prices (item VARCHAR2(20) PRIMARY KEY, price NUMBER(8, 2));

CREATE OR REPLACE PROCEDURE set_price(p_item VARCHAR2, p_price NUMBER) IS
BEGIN
    IF p_price <= 0 THEN
        RAISE_APPLICATION_ERROR(-20001, 'A price must be positive');
    END IF;
    MERGE INTO prices t
    USING (SELECT p_item AS item, p_price AS price FROM dual) s
    ON (t.item = s.item)
    WHEN MATCHED THEN UPDATE SET price = s.price
    WHEN NOT MATCHED THEN INSERT (item, price) VALUES (s.item, s.price);
END;
/

BEGIN
    set_price('tea', 4.5);
    set_price('tea', 5);
    set_price('tea', -1);
EXCEPTION
    WHEN OTHERS THEN
        DBMS_OUTPUT.PUT_LINE(SQLERRM);
END;
/

SELECT * FROM prices;
```

## Things to remember

- Nothing is saved until `COMMIT`, except that `CREATE`, `ALTER` and `DROP` commit by themselves.
- Empty text is `NULL`.
- `DATE` has a time of day.

## What is missing

`MODEL`, flashback queries, database links, `DBMS_SCHEDULER`, splitting partitions, and Oracle's own output for `EXPLAIN PLAN`. [Known limits](limits.md) has the rest.

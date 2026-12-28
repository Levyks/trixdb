-- The same database, now in Oracle's SQL.
BEGIN
    FOR t IN (SELECT table_name FROM user_tables WHERE table_name = 'STAFF') LOOP
        EXECUTE IMMEDIATE 'DROP TABLE staff';
    END LOOP;
END;
/

CREATE TABLE staff (
    id     NUMBER PRIMARY KEY,
    name   VARCHAR2(40) NOT NULL,
    boss   NUMBER REFERENCES staff (id),
    salary NUMBER(10, 2),
    hired  DATE
);

INSERT INTO staff VALUES (1, 'Marta', NULL, 9000, DATE '2019-03-01');
INSERT INTO staff VALUES (2, 'Ivo',   1,    6200, DATE '2020-07-15');
INSERT INTO staff VALUES (3, 'Lena',  1,    6400, DATE '2021-01-04');
INSERT INTO staff VALUES (4, 'Omar',  2,    NULL, DATE '2023-09-20');
COMMIT;

SELECT LPAD(' ', 2 * (LEVEL - 1)) || name AS who, LEVEL AS depth,
       SYS_CONNECT_BY_PATH(name, '/') AS path
FROM staff
START WITH boss IS NULL
CONNECT BY PRIOR id = boss
ORDER SIBLINGS BY name;

SELECT s.name, NVL(b.name, 'nobody') AS boss, NVL(TO_CHAR(s.salary, '99G999D00'), 'unknown') AS salary,
       TO_CHAR(s.hired, 'DD/MM/YYYY') AS hired,
       DECODE(TRUNC(s.hired, 'YYYY'), DATE '2019-01-01', 'founder', 'joined later') AS note
FROM staff s, staff b
WHERE s.boss = b.id (+)
ORDER BY s.id;

-- PL/SQL: a function, a loop, an exception, and what it prints.
CREATE OR REPLACE FUNCTION factorial(n NUMBER) RETURN NUMBER IS
BEGIN
    IF n < 0 THEN
        RAISE_APPLICATION_ERROR(-20001, 'No factorial of ' || n);
    END IF;
    RETURN CASE WHEN n < 2 THEN 1 ELSE n * factorial(n - 1) END;
END;
/

DECLARE
    TYPE numbers IS TABLE OF NUMBER;
    wanted numbers := numbers(3, 5, 20, -1);
BEGIN
    FOR i IN 1 .. wanted.COUNT LOOP
        DBMS_OUTPUT.PUT_LINE(wanted(i) || '! = ' || factorial(wanted(i)));
    END LOOP;
EXCEPTION
    WHEN OTHERS THEN
        DBMS_OUTPUT.PUT_LINE('Stopped: ' || SQLERRM);
END;
/

SELECT LEVEL AS n, factorial(LEVEL) AS result FROM dual CONNECT BY LEVEL <= 6;

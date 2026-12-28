-- Interval partitioning, as in Oracle: a month appears when its first row does.
BEGIN
    FOR t IN (SELECT table_name FROM user_tables WHERE table_name = 'INVOICES') LOOP
        EXECUTE IMMEDIATE 'DROP TABLE invoices';
    END LOOP;
END;
/

CREATE TABLE invoices (
    id     NUMBER PRIMARY KEY,
    issued DATE NOT NULL,
    amount NUMBER(12, 2)
)
PARTITION BY RANGE (issued) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) (
    PARTITION p_old VALUES LESS THAN (DATE '2026-01-01')
);

INSERT INTO invoices VALUES (1, DATE '2025-11-20', 100);
INSERT INTO invoices VALUES (2, DATE '2026-02-03', 250);
INSERT INTO invoices VALUES (3, DATE '2026-02-17', 75.5);
INSERT INTO invoices VALUES (4, DATE '2026-06-30', 990);
COMMIT;

SELECT partition_position, partition_name, high_value
FROM user_tab_partitions
WHERE table_name = 'INVOICES'
ORDER BY partition_position;

-- Only the partition of february is read.
EXPLAIN PLAN FOR
SELECT SUM(amount) FROM invoices
WHERE issued >= DATE '2026-02-01' AND issued < DATE '2026-03-01';

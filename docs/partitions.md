# Partitions

A partitioned table is stored in parts. A query for one month reads only that month, and old rows go by dropping their partition instead of deleting them one by one. SQLite and H2 don't have this.

## In MySQL's SQL

```sql mysql
CREATE TABLE readings (
    meter   INT NOT NULL,
    read_at DATETIME NOT NULL,
    kwh     DECIMAL(10, 3) NOT NULL,
    PRIMARY KEY (meter, read_at)
)
PARTITION BY RANGE COLUMNS (read_at) (
    PARTITION january  VALUES LESS THAN ('2026-02-01'),
    PARTITION february VALUES LESS THAN ('2026-03-01'),
    PARTITION later    VALUES LESS THAN (MAXVALUE)
);

INSERT INTO readings VALUES
    (1, '2026-01-05', 10.25), (1, '2026-02-05', 11.7), (1, '2026-03-05', 9.99);

ALTER TABLE readings DROP PARTITION january;
SELECT * FROM readings;
```

`RANGE`, `LIST`, `HASH` and `KEY` work, over columns or an expression such as `YEAR(read_at)`. As in MySQL, a primary or unique key must contain the partitioning columns.

## In Oracle's SQL

Interval partitions appear when their first row does:

```sql oracle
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
COMMIT;

SELECT partition_name, high_value
FROM user_tab_partitions
WHERE table_name = 'INVOICES';
```

A key that doesn't contain the partitioning column is fine here, as in Oracle.

## Partitions that come and go

TrixDB adds two things of its own. MySQL sessions get intervals too, and `RETENTION` drops partitions that are too old:

```sql mysql
CREATE TABLE events (
    id   BIGINT NOT NULL,
    ts   DATETIME NOT NULL,
    kind VARCHAR(20) NOT NULL,
    PRIMARY KEY (id, ts)
)
PARTITION BY RANGE COLUMNS (ts) INTERVAL 1 DAY RETENTION 30 DAY;

INSERT INTO events VALUES (1, NOW(), 'login');
SELECT partition_name FROM information_schema.partitions WHERE table_name = 'events';
```

In Oracle's SQL it is written `RETENTION (NUMTODSINTERVAL(30, 'DAY'))` after the interval. A thread in the background looks for expired partitions every minute, and `retention_janitor_interval` of the builder changes that. In the browser there are no threads, so nothing expires in the playground.

## See which parts are read

`EXPLAIN` names the partitions. Look for `selected_partitions` and `partitions`:

```sql mysql
CREATE TABLE logs (day DATE NOT NULL, line TEXT)
PARTITION BY RANGE COLUMNS (day) INTERVAL 1 MONTH;
INSERT INTO logs VALUES ('2026-01-10', 'a'), ('2026-02-10', 'b'), ('2026-03-10', 'c');

EXPLAIN SELECT * FROM logs WHERE day >= '2026-02-01' AND day < '2026-03-01';
```

## What is missing

You can't yet add, split or reorganize partitions, make subpartitions, or select from one by its name. Interval partitions make most of that unnecessary.

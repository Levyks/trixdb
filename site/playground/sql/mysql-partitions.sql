-- Each month is a partition of its own. Dropping one doesn't touch the others.
DROP TABLE IF EXISTS readings;

CREATE TABLE readings (
    meter   INT NOT NULL,
    read_at DATETIME NOT NULL,
    kwh     DECIMAL(10, 3) NOT NULL,
    PRIMARY KEY (meter, read_at)
)
PARTITION BY RANGE COLUMNS (read_at) (
    PARTITION january  VALUES LESS THAN ('2026-02-01'),
    PARTITION february VALUES LESS THAN ('2026-03-01'),
    PARTITION march    VALUES LESS THAN ('2026-04-01')
);

INSERT INTO readings VALUES
    (1, '2026-01-05 08:00:00', 10.250), (2, '2026-01-05 08:00:00', 7.900),
    (1, '2026-02-05 08:00:00', 11.700), (2, '2026-02-05 08:00:00', 8.100),
    (1, '2026-03-05 08:00:00',  9.990);

SELECT partition_name, partition_description
FROM information_schema.partitions
WHERE table_name = 'readings'
ORDER BY partition_ordinal_position;

-- Only february is read.
EXPLAIN SELECT SUM(kwh) FROM readings
WHERE read_at >= '2026-02-01' AND read_at < '2026-03-01';

ALTER TABLE readings DROP PARTITION january;
SELECT COUNT(*) AS left_over, MIN(read_at) AS oldest FROM readings;

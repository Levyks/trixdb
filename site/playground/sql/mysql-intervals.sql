-- Beyond MySQL: partitions that appear by themselves, one for each day.
DROP TABLE IF EXISTS events;

CREATE TABLE events (
    id   BIGINT NOT NULL,
    ts   DATETIME NOT NULL,
    kind VARCHAR(20) NOT NULL,
    PRIMARY KEY (id, ts)
)
PARTITION BY RANGE COLUMNS (ts) INTERVAL 1 DAY;

INSERT INTO events VALUES
    (1, '2026-05-01 09:00:00', 'login'), (2, '2026-05-01 17:30:00', 'logout'),
    (3, '2026-05-02 10:00:00', 'login'), (4, '2026-05-09 11:00:00', 'login');

SELECT partition_name, partition_description
FROM information_schema.partitions
WHERE table_name = 'events'
ORDER BY partition_ordinal_position;

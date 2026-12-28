# Known limits

TrixDB is young, and version 0.2 says so. It is ready for tests, prototypes and tools. Try it with your own queries before you trust it with more, and keep backups.

## Compared with the real servers

Both dialects are large, and TrixDB doesn't have everything. What it lacks usually fails with an error instead of a wrong answer. These are the gaps people meet first:

| | MySQL | Oracle |
|---|---|---|
| Partitions | `ADD`, `REORGANIZE`, subpartitions, `PARTITION (p0)` in a query | `SPLIT`, subpartitions, `PARTITION (p)` in a query |
| Queries | `JSON_TABLE` | `MODEL`, flashback, database links |
| Programs | | `DBMS_SCHEDULER` and most other packages |
| Loading | `LOAD DATA` | SQL*Loader, Data Pump |
| Transactions | XA | |
| Plans | The output of `EXPLAIN` is TrixDB's own | The same |

An expression can nest 128 levels deep.

## Compared with a server

- One process opens a database file. Others connect to it over the network.
- There is no replication and no backup while it runs. Copy the file while it is closed.
- The listeners don't encrypt. Keep them on your machine or behind a tunnel.

## Compared with SQLite

On most statements TrixDB is slower than SQLite, about twice as slow over a mixed set of them. It is ahead in grouping, window functions and reads from several threads. [Speed](performance) has the numbers. TrixDB is for programs that need the SQL of Oracle or MySQL.

## Something is wrong?

If a statement works on the real server and not here, or gives another answer, please [open an issue](https://github.com/Levyks/trixdb/issues). A link from the playground is the best way to show it.

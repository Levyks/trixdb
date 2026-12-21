# MySQL isolation control

The independent MySQL 8.4.13 reference used image
`sha256:2eefa37102820b382a2655dd5f0d3c237dc9e7101881cf8606f0552b134676ac`.
Two connections each read the initial counter before either writes. The first
commits before the second writes. Both commits succeeded in each case.

| Statement | Reads | Affected rows | Final counter |
| --- | --- | --- | --- |
| `UPDATE counters SET n=1 WHERE id=1` | 0, 0 | 1, 0 | 1 |
| `UPDATE counters SET n=n+1 WHERE id=1` | 0, 0 | 1, 1 | 2 |

The server reported `REPEATABLE-READ` and autocommit 1 before the explicit
transactions. This control establishes the stale-literal behavior for this
schedule, including the successful no-change second UPDATE.

With the official image already installed, run
`python -B review/mysql/isolation_reference.py`. The script uses
`--pull=never`, a new network-isolated container, and a temporary data
filesystem. It stops only the container it creates.

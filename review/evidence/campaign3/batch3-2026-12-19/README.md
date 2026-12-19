# Oracle TNS and JDBC

The JDBC partition probe reproduces ojdbc's LONG fetch of
`USER_TAB_PARTITIONS.HIGH_VALUE`. The wire writer now emits LONG pieces and
their terminator. Temporary JDBC LOB writes use session-owned locators.
The store bounds total temporary bytes by the connection's LOB budget, caps
locator count, rejects sparse writes and invalid character data on bind, and
releases data on free or disconnect. Existing read locators remain bounded
separately. Persistent locator mutation and DBMS_LOB writes remain unsupported.

Real ojdbc 23.5.0.24.07 on JDK 21 passed the five network probes. The partition
and LOB write probes were also exercised against a disposable Oracle Free 23
fixture. LOB coverage includes CLOB, NCLOB and BLOB reads, prefetch disabled,
direct binds, temporary locators written in pieces, and character/binary
streams. The piecewise and stream cases include supplementary Unicode. The
large direct-string case uses BMP text because the reference driver itself
showed a supplementary-character mismatch for the larger direct bind.

## Measurements

The server allocation sites were sampled with the existing `wire_patterns`
and `bench/campaign3/wire_sites.py` dhat tooling. The guard now borrows the
normalized prefix when possible. Before/after server allocations per request
were 33.1/32.1 for point, 100.8/98.8 for 100 rows, 203.8/192.8 for 1,000 rows,
89.2/87.2 for insert and 86.2/84.2 for update. Client allocations are included
in the ordinary counting-allocator totals and dominate the range totals.
The profiling runs used three warmups and 20 measured requests, or five for
1,000 rows. These counts isolate the guard change and precede the final
temporary-LOB bind handling.

`paired-trials.json` records three alternating paired release trials on
Windows 11, Ryzen 7 8700F. The host was not exclusively reserved. Each table
entry below is the median of the three reported trial percentiles or rates,
not a percentile pooled across requests. Engine baseline is 21ee6a72 with
the same benchmark shapes, and candidate is 68878c45. The TNS baseline is
3f5dd338 with wire 4ec411c2, and the candidate uses wire 943c9f7. Both wire
binaries use the same verification and reporting harness. Engine result
checksums matched in every trial. Separate `WIRE_PATTERNS_VERIFY=1` runs
checked row values and committed writes with matching checksums for all six
TNS shapes. TNS runs use an in-memory database and loopback, so their commits
are not durable disk measurements. Engine write runs use the file backend.

Reproduce from separate clean worktrees using the matching wire pins. For
the engine baseline, overlay the candidate's
`bench/src/bin/query_patterns.rs` onto 21ee6a72. For the wire baseline,
overlay the candidate's `bench/src/bin/wire_patterns.rs` onto 3f5dd338.
Build each release executable through `review/roadmap/check.py bench 1800
build --locked --release --bin query_patterns` and the analogous
`--bin wire_patterns` command. Run
`python -B paired_trials.py ENGINE_BEFORE ENGINE_AFTER WIRE_BEFORE WIRE_AFTER`
from this directory. Run the six wire patterns separately with
`WIRE_PATTERNS_VERIFY=1` for the correctness pass.

### Median trial results

| Workload | Dialect | p50 µs before → after | p99 µs before → after | Requests/s before → after |
| --- | --- | ---: | ---: | ---: |
| engine scalar_correlated_projection | oracle | 77.0 → 52.5 | 141.9 → 63.3 | 11,417 → 18,745 |
| engine scalar_correlated_projection | mysql | 93.4 → 51.7 | 134.7 → 60.4 | 10,451 → 19,112 |
| engine join_range_100 | oracle | 129.7 → 117.3 | 205.4 → 296.3 | 7,066 → 8,057 |
| engine join_range_100 | mysql | 133.6 → 175.5 | 219.6 → 356.7 | 6,849 → 5,588 |
| engine pk_point | oracle | 2.4 → 3.7 | 3.5 → 4.6 | 401,510 → 262,750 |
| engine pk_point | mysql | 2.7 → 2.6 | 3.4 → 3.5 | 358,590 → 367,945 |
| engine insert_commit | oracle | 1,225.1 → 1,311.5 | 1,785.6 → 3,425.4 | 809 → 725 |
| engine insert_commit | mysql | 1,395.8 → 1,364.3 | 7,191.6 → 2,047.0 | 601 → 718 |
| engine update_pk_commit | oracle | 4,207.2 → 1,347.5 | 4,498.5 → 1,653.8 | 237 → 753 |
| engine update_pk_commit | mysql | 4,209.7 → 1,342.7 | 4,827.6 → 3,123.9 | 234 → 777 |
| wire pk_point | TNS | 82.0 → 80.9 | 170.3 → 170.8 | 11,527 → 11,418 |
| wire pk_point_text | TNS | 73.0 → 73.6 | 190.8 → 184.0 | 10,224 → 10,218 |
| wire range_100 | TNS | 218.6 → 218.0 | 412.0 → 387.6 | 4,174 → 4,290 |
| wire range_1000 | TNS | 1,579.7 → 1,555.3 | 2,202.2 → 2,036.9 | 608 → 615 |
| wire insert_commit | TNS | 131.8 → 130.1 | 250.0 → 251.7 | 6,951 → 7,032 |
| wire update_commit | TNS | 124.1 → 127.1 | 256.9 → 269.6 | 7,215 → 6,949 |
| engine pk_point (long) | oracle | 2.2 → 3.4 | 4.1 → 4.2 | 407,840 → 299,513 |
| engine pk_point (long) | mysql | 2.2 → 2.3 | 3.9 → 3.3 | 425,103 → 443,317 |
| engine join_range_100 (long) | oracle | 123.2 → 113.6 | 225.5 → 193.7 | 7,527 → 8,167 |
| engine join_range_100 (long) | mysql | 108.2 → 105.3 | 191.8 → 221.9 | 8,353 → 8,516 |

Long trials used 10,000 point executions and 1,500 join executions per
dialect, with 100 warmups. Join latency varied substantially across
trials. Oracle point p50 was 2.2 → 3.4 µs in the long trials despite
unchanged allocation counts. A code-layout or host effect remains
possible. The point regression is unresolved. The original join
trials also showed a MySQL median slowdown, which did not recur
in the longer trials. Durable insert and wire update results are
mixed and sensitive to host and filesystem activity.

Follow up with `python -B followup_trials.py ENGINE_BEFORE ENGINE_AFTER`.

## Verification

The paired wire checkout passed locked all-target tests and strict
all-feature Clippy. The paired TrixDB checkout passed locked workspace
tests, the five explicit JDBC network tests with the local jar and JDK 21,
strict workspace Clippy, bench all-target check, and graph selftest/check.
The public adapter also compiles against the previous wire pin. The
new JDBC behavior requires wire 943c9f7; the previous pin is retained
until the wire change is integrated by its owner.

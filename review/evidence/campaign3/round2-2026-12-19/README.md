# Campaign 3 round 2: allocations and the allocator (2026-12-19)

Constant-factor work after [round 1](../round1-2026-12-18/README.md) closed the algorithmic leads. Only the query
patterns on the memory backend were rerun, once per allocator; the layer grid, file backend, SQLite comparison and
profiles were not, so round 1 stays the reference for those.

## What changed

| Commit | Change |
|---|---|
| `e0eab8cb` | Catalog name lookups borrow instead of allocating; the session keeps its binding key between statements; a lone bind slot fills without a new arena. |
| `c09fc52d` | V2 rows decode into the buffer in place (text keeps its allocation, Oracle's ROWNUM no longer clears it); grouping and streaming DISTINCT key rows through reused slots; the indexed nested loop rechecks keys and probes index entries without allocating. |
| `ae48a3a5` | The packaged native library (`trixdb-ffi`, feature `native-allocator`) installs mimalloc. |

Verified at `ae48a3a5`'s source: every workspace test (100 binaries), strict clippy, the wasm memory build, and the
FFI tests and clippy with the allocator on. The Java acceptance with a rebuilt native library was not run.

## Files

- `latency/patterns-memory-1.json`: system allocator (the counting allocator over the Windows heap).
- `latency/patterns-memory-mimalloc.json`: the same binary built with `--features mimalloc`.
- [`summary/vs-round1-2026-12-18.md`](summary/vs-round1-2026-12-18.md): system allocator against round 1's first
  memory run.

Both were built from the final source before formatting and a clippy-only change, so their manifests record a dirty
tree on `4a173b7f`.

## Result

Prepared statements, memory backend, p50, system allocator unless stated:

| Pattern | Round 1 | Round 2 | Allocations per execution |
|---|---|---|---|
| `GROUP BY status` | 19.7 / 22.6 ms (Oracle / MySQL) | 9.9 / 13.6 ms | 200k -> about 200 |
| Join with grouping | 112 / 96 ms | 76 / 66 ms | 938k -> 331-342k |
| `DISTINCT region` | 3.0 / 3.1 ms | 2.1 / 2.2 ms | 41k -> 21k |
| Window `ROW_NUMBER` | 183 / 149 us | 146 / 133 us | 1,243 -> 733 |
| Primary-key read | 3.4 / 4.7 us | 3.2 / 4.1 us | 40 -> 24 / 60 -> 38 |
| Single-row insert | 12.0 / 12.5 us | 11.2 / 11.3 us | 136 -> 108 / 155 -> 126 |

mimalloc over the system allocator, same code: median 1.28x across the 52 prepared samples, 1.02x to 1.55x. Point
reads become 2.5 us (Oracle) and 3.2 us (MySQL), single-row commits 7-9 us.

## Open check

MySQL `scan_filter` and `count_star`, and Oracle `count_star`, read slower in this run than in round 1's first memory
run (`scan_filter` 2.8 -> 4.4 ms). Round 1's own two memory runs disagreed on `scan_filter` by the same margin
(2.8 and 4.6 ms), and an isolated A/B against round 1's binary was cut short because the machine was needed. Repeat
it on a quiet host before trusting either direction: build the previous commit in a sibling worktree (the bench
needs `../tnswire`) and run `query_patterns --filter scan_filter --dialect mysql` on both, several times.

## Left

- Oracle `NUMBER` filters evaluate on decoded decimals, while MySQL integers are filtered on the encoded bytes
  (`scan_filter`: 6.3 ms Oracle against 2.9 ms MySQL). Extending the raw-predicate path to decimals is the next scan
  lead.
- Join with grouping still allocates about seven times per joined row: the probed row's buffer, cloned right values
  in the joined row, and per-group key vectors in the indexed loop.
- The result schema is cloned per execution on the direct point path (`Vec<ColumnMeta>`), about five allocations of
  the remaining 24.

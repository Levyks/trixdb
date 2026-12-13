# TrixDB dialect support matrix (D3.7)

This is the checked-in support matrix for the shared embedded subset. Both
dialects operate on the same catalog objects under one deterministic
identifier policy (Oracle uppercase folding). Anything not listed here is
unsupported and must fail explicitly rather than degrade silently.

## Type domain and exact limits

| Type | Representation | Exact limits | Rejections |
|---|---|---|---|
| INTEGER / INT / BIGINT | signed Int64 | -2^63 ..= 2^63-1 | MySQL unsigned 64-bit values above 2^63-1 cannot be represented; lossy input is rejected, never truncated |
| NUMBER(p,s) / DECIMAL | rust_decimal fast path + Int64 integer fast path | rust_decimal capacity (96-bit significand, scale 0..=28) | arbitrary-precision input beyond capacity is rejected at ingress/conversion |
| FLOAT / DOUBLE | finite Float64 | IEEE-754 finite range | NaN, +Inf, -Inf rejected at binds, arithmetic, casts and assignments |
| VARCHAR(n) / CHAR | UTF-8 string | binary (byte-wise) comparison only | no collation support; collation-aware ordering is future format work |
| TIMESTAMP | UTC microseconds since epoch (i64) | microsecond precision, UTC only | zero dates and timezone-bearing values cannot be represented; rejected at input conversion |
| RAW / BLOB | bytes | binary comparison | — |
| BOOLEAN | bool | — | — |

## Identifier policy

Unquoted identifiers fold to the Oracle uppercase canonical spelling in both
dialects. Quoted identifiers stay exact. MySQL backticks are ordinary quotes
in this subset. Duplicate canonical names are rejected at DDL.

## Statement support by dialect

| Feature | Oracle | MySQL |
|---|---|---|
| SELECT/INSERT/UPDATE/DELETE, joins, subqueries, grouping | yes | yes |
| ROWNUM pseudo-column | yes | no (bind error) |
| Sequences (CREATE/NEXTVAL/CURRVAL) | yes | no (rejected) |
| NVL / SYSDATE / SYSTIMESTAMP / TO_DATE | yes | no (bind error) |
| IFNULL / NOW() | no (bind error) | yes |
| COALESCE / UPPER / LOWER / LENGTH | yes | yes |
| `\|\|` concatenation | yes (NULL-as-empty) | no (rejected) |
| CONCAT() | yes (Oracle NULL semantics) | yes (NULL propagates) |
| ORDER BY NULL default | last-asc / first-desc | first-asc / last-desc |
| Oracle dictionary virtual tables | yes | no |
| START TRANSACTION / SET autocommit | no (rejected) | yes |
| SET TRANSACTION READ WRITE | yes (no-op, describes the model) | yes (same) |
| SET TRANSACTION other characteristics | no (explicit error) | no (explicit error) |
| Implicit DDL commits | yes | yes |
| Interval/range partitioning | yes | yes (shared physical objects) |
| Savepoints | yes | yes |

## Transaction model

One read-write snapshot transaction model. No isolation-level selection, no
read-only transactions, no distributed transactions. See
`crates/trixdb-sql/tests/txn_state_machine.rs` for the state machine.

## Stored expressions

Views and column defaults persist their creation context (dialect, schema,
empty-string policy) and rebind under it regardless of the caller's session
language — verified cross-dialect in both directions including reopen.

## Deferred extensions

Unsigned 64-bit integers, arbitrary-precision decimals, collations, zero
dates and timezone-bearing timestamps are explicitly deferred to future
type/format work backed by a concrete client workload. Until then, lossy
input and incorrect metadata are rejected rather than approximated.

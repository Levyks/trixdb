# Engine request #5 — chunked LOB streaming contract (B2)

**Status:** open; affects B2 chunked LOB streaming obligation and JDBC `Blob`/`Clob` lifetime.
**Owner:** engine public `trixdb` facade (with bindings/FFI adapter after the contract lands).
**Reproducer:** [`ChunkedLobProbe.java`](ChunkedLobProbe.java), [`run.ps1`](run.ps1).

## Observed behavior

Running the reproducer after `mvn package -DskipTests` in `bindings/java`:

```text
ffi_fetch_max_bytes=4096 rows=1 batch_bytes=5242880 value_bytes=5242880 eof=true
jdbc_blob_class=javax.sql.rowset.serial.SerialBlob blob_length=5242880 fetchSize=1
observation=no chunked LOB reader/handle API; full value is materialized per row
```

A 5 MiB MySQL `LONGBLOB` is returned in one `RowBatch` with `batch_bytes=5242880` and a single `FfiValue.Bytes` of 5,242,880 bytes even when `TrixCursor::fetch(1, 4096)` requests a 4 KiB byte budget. Engine `FetchLimits` documents `max_bytes` as a soft batch budget and the one-oversize-row progress rule; `hard_value_cap_bytes` defaults to 64 MiB. FFI encodes the complete value into one JNI `byte[]`, and JDBC `TrixLobSupport` exposes only a materialized `javax.sql.rowset.serial.SerialBlob`/`SerialClob` snapshot with `free()`.

There is no public engine/FFI operation to fetch a large binary/text cell as a bounded chunk stream or to read by offset without materializing the whole cell. JDBC cannot implement genuine `Blob`/`Clob` streaming (bounded per-chunk JNI transfers, close/free invalidation, large-value limits) without duplicating storage or faking a locator.

`crates/trixdb-core/src/types.rs` also notes that `DataType::Blob` is "delivered to clients through a LOB locator" for Oracle, while `Value::Bytes`/`Varchar` currently carry the complete payload on the row path; `FfiValue` has no LOB handle variant.

## Required behavior and proposed public interface

Add an opt-in chunked-value read path on the public `trixdb` facade (existing `fetch_bounded` and `Value` behavior stays compatible for normal values). Suggested additive contract; exact naming can be reviewed by the engine owner:

```rust
/// Opt-in lazy handling for large textual/binary values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LobLimits {
    /// Cells larger than this stay as opaque handles (smaller values stay inline).
    pub inline_threshold_bytes: usize,
    /// Largest chunk a single read may return.
    pub max_chunk_bytes: usize,
    /// Optional total bytes readable from one handle (None = engine limit).
    pub max_total_bytes: Option<u64>,
}

/// Opaque, cursor-scoped handle. Not a SQL locator and not persistable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LobHandle(/* opaque id */);

/// One bounded read from a handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LobChunk {
    pub offset: u64,
    pub bytes: Vec<u8>,
    /// True when this chunk reaches the end of the value.
    pub eof: bool,
}

/// Row cell returned by the lazy fetch path.
pub enum LazyCell {
    Value(Value),
    TextLob(LobHandle),
    BinaryLob(LobHandle),
}

pub struct LazyRow { pub values: Vec<LazyCell> }

impl QueryCursor {
    /// Existing `fetch_bounded` remains unchanged. This opt-in path returns
    /// handles for large cells instead of materializing them.
    pub fn fetch_bounded_lazy(
        &mut self,
        fetch: FetchLimits,
        lob: LobLimits,
    ) -> Result<Vec<LazyRow>, DbError>;

    /// Read at most `max_bytes` starting at `offset`; `max_bytes` must be
    /// nonzero and <= `LobLimits::max_chunk_bytes`.
    pub fn read_lob(
        &mut self,
        handle: LobHandle,
        offset: u64,
        max_bytes: usize,
    ) -> Result<LobChunk, DbError>;

    /// Release a handle early without draining the value.
    pub fn release_lob(&mut self, handle: LobHandle) -> Result<(), DbError>;
}
```

Ownership/lifetime and error semantics:

- A `LobHandle` is valid only on the originating `QueryCursor` while it is open; it is invalidated by `close`, `close_checked`, dropping the cursor, session reset/rollback, or cancellation. A stale/cross-cursor handle returns `DbError::HandleClosed` (no process crash or wrong-row read).
- `read_lob` is random-access by byte offset for binary LOBs and by encoded UTF-8 byte offset for text LOBs (JDBC `Blob`/`Clob` character decoding happens in the driver); `read_lob` returns at most `max_bytes` bytes and never allocates the full cell. Offsets past EOF return an empty chunk with `eof=true`; malformed/overflowing offsets return `DbError::TypeMismatch` or `ResourceExceeded`.
- Limits are enforced before allocation: `fetch_bounded_lazy` returns `DbError::ResourceExceeded` when the engine cannot expose a cell lazily or a configured total limit is exceeded; cancellation returns `DbError::Cancelled` consistently across fetch/read.
- `release_lob`/cursor close reclaims native state regardless of how many bytes were read; repeated release is harmless or returns a closed-handle error as documented.

FFI/JDBC adapter expected after the engine contract: a `TrixLobReader` (or cursor method) with one JNI call per bounded chunk, explicit `read(offset,maxBytes)`/`close`, ABI-locked `LobHandle` mapping, and JDBC `Blob`/`Clob` streams that fetch chunks on demand and invalidate on `free()`/ResultSet close. Inline values and existing result metadata stay unchanged; no per-cell JNI calls for ordinary scalar columns. Proposed error surface in JDBC is `SQLException` with SQLState mapped from the engine error and bounded stream reads; no fabricated vendor locator is claimed.

## Acceptance proof for closing request

- 5 MiB LONGBLOB/CLOB reproducer: lazy fetch returns a handle; repeated `read_lob` calls with e.g. 64 KiB chunks transfer the value without one 5 MiB allocation; early close releases native state; stale handle is rejected.
- Both MySQL `LONGBLOB`/`LONGTEXT` and Oracle `BLOB`/`CLOB` profiles.
- FFI/JNI measurement shows chunk calls read bounded bytes; JDBC `Blob`/`Clob` creation/streaming works after the binding update and existing scalar type/performance tests stay unchanged.

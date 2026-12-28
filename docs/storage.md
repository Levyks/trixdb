# Files and memory

The same database runs in memory or in a file. Only the call that opens it changes.

```rust
use trixdb::{Database, DbError, SessionConfig, Value};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let folder = tempfile::tempdir()?;
# let path = folder.path().join("shop.trix");
let db = Database::open(&path)?;
let mut session = db.session_with(SessionConfig::mysql())?;
session.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[])?;
session.execute("INSERT INTO t VALUES (1)", &[])?;
drop(session);
db.close()?;

let again = Database::open(&path)?;
let mut session = again.session_with(SessionConfig::mysql())?;
let rows = session.query("SELECT COUNT(*) FROM t", &[])?.into_rows()?;
assert_eq!(rows[0].values[0], Value::Int64(1));
# Ok(())
# }
```

The path becomes a folder with one file in it. One process opens it at a time. For several, [listen on the network](network.md).

## Settings

```rust
use trixdb::{Database, DbError, Durability};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let folder = tempfile::tempdir()?;
# let path = folder.path().join("shop.trix");
let db = Database::builder()
    .page_cache_bytes(64 * 1024 * 1024)
    .durability(Durability::Immediate)
    .open(&path)?;
# Ok(())
# }
```

- **`page_cache_bytes`** is how much of the file stays in memory, 256 MB unless you say otherwise. It fills as pages are read. What you read again and again should fit.
- **`durability`** is `Immediate` by default: a commit that returned survives a crash. With `None` commits are much faster, but a crash can lose those since the last `db.sync()`.

## In the browser

Without its default features TrixDB is only the in-memory database, and compiles to WebAssembly. The [playground](playground) is that build.

```powershell
cargo add trixdb --no-default-features
cargo build --target wasm32-unknown-unknown
```

There are no threads there, so old partitions don't expire by themselves, and a query that has to wait for a lock fails instead.

## Versions

The file format can still change. A file from an incompatible version is refused, not converted, so keep your migrations and a way to load your data again.

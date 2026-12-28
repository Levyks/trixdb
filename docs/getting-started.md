# Your first queries

TrixDB is a library, like SQLite or H2. It runs inside your program, in memory or in a file, and understands the SQL of Oracle and of MySQL. You can try both in the [playground](playground) without installing anything.

## Create a project

```powershell
cargo new shop
cd shop
cargo add trixdb
```

That is all. TrixDB is written in Rust, so there is no C library to build and no server to start.

## Write and read

Replace `src/main.rs`:

```rust
use trixdb::{Database, DbError, SessionConfig, params, query_one};

fn main() -> Result<(), DbError> {
    let db = Database::in_memory()?;
    let mut session = db.session_with(SessionConfig::mysql())?;

    session.execute(
        "CREATE TABLE products (
            id    INT AUTO_INCREMENT PRIMARY KEY,
            name  VARCHAR(40),
            price DECIMAL(8, 2)
        )",
        &[],
    )?;
    let insert = "INSERT INTO products (name, price) VALUES ('Tea', 4.50), ('Cocoa', 6.00)";
    session.execute(insert, &[])?;

    let cheapest = session.prepare("SELECT name FROM products WHERE price < ? ORDER BY price")?;
    let row = query_one(&mut session, &cheapest, params![5_i64])?;
    let name: &str = row.get("name")?;
    assert_eq!(name, "Tea");
    Ok(())
}
```

What happened there:

- `Database` is the database. `Database::in_memory()` disappears with the program, and `Database::open("shop.trix")` keeps it on disk.
- A `Session` is one connection to it. It has its own transaction and speaks one dialect. Open as many as you need, on any thread.
- Calls return their result directly. There is no async runtime.

## The same in Oracle's SQL

`db.session()` opens an Oracle session. Placeholders are `:1`, and nothing is saved until you commit:

```rust
use trixdb::{Database, DbError, params, query_one};

fn main() -> Result<(), DbError> {
    let db = Database::in_memory()?;
    let mut session = db.session()?;

    let table = "CREATE TABLE products (id NUMBER PRIMARY KEY, name VARCHAR2(40), price NUMBER(8, 2))";
    session.execute(table, &[])?;
    session.execute("INSERT INTO products VALUES (1, 'Tea', 4.5)", &[])?;
    session.commit()?;

    let find = session.prepare("SELECT NVL(name, 'unnamed') AS name FROM products WHERE id = :1")?;
    let row = query_one(&mut session, &find, params![1_i64])?;
    let name: &str = row.get("name")?;
    assert_eq!(name, "Tea");
    Ok(())
}
```

## Where to go next

- Your tests start a database in a container? [Replace it](testing.md).
- Your program is in Java or .NET? There are packages for [Java](java.md) and [.NET](dotnet.md). From any other language, [connect over the network](network.md).
- You need both dialects? They [share one database](dialects.md).

# Transactions

Several sessions can read and write at the same time. Readers never wait for writers. Two transactions that change the same row wait for each other, as in Oracle and MySQL.

## In Rust

A `TransactionGuard` rolls back unless you commit it, also when the function returns early with an error:

```rust
use trixdb::{Database, DbError, SessionConfig, TransactionGuard, params};

fn main() -> Result<(), DbError> {
    let db = Database::in_memory()?;
    let mut session = db.session_with(SessionConfig::mysql())?;
    session.execute("CREATE TABLE accounts (id INT PRIMARY KEY, balance DECIMAL(10, 2) NOT NULL)", &[])?;
    session.execute("INSERT INTO accounts VALUES (1, 100), (2, 0)", &[])?;

    let mut tx = TransactionGuard::begin(&mut session)?;
    tx.execute("UPDATE accounts SET balance = balance - ? WHERE id = ?", params![30_i64, 1_i64])?;
    tx.execute("UPDATE accounts SET balance = balance + ? WHERE id = ?", params![30_i64, 2_i64])?;
    let receipt = tx.commit()?;
    assert!(!receipt.durable); // in memory, so nothing survives a crash
    Ok(())
}
```

## In SQL

```sql mysql
CREATE TABLE stock (item VARCHAR(20) PRIMARY KEY, amount INT NOT NULL);
INSERT INTO stock VALUES ('lamp', 3);

START TRANSACTION;
SELECT amount FROM stock WHERE item = 'lamp' FOR UPDATE;
UPDATE stock SET amount = amount - 1 WHERE item = 'lamp';
SAVEPOINT before_mistake;
DELETE FROM stock;
ROLLBACK TO SAVEPOINT before_mistake;
COMMIT;

SELECT * FROM stock;
```

`FOR UPDATE` and `FOR SHARE` work, with `NOWAIT` and `SKIP LOCKED`.

## Isolation

A MySQL session starts with `REPEATABLE READ`: a transaction sees one moment of the database. An Oracle session starts with `READ COMMITTED`: each statement sees what was committed when it began. `SET TRANSACTION ISOLATION LEVEL` changes it, up to `SERIALIZABLE`.

## When a commit fails

- **A conflict.** Another transaction got there first. Nothing was saved. Run the whole transaction again.
- **An unknown outcome.** The disk failed at the wrong moment, and nobody can say whether the commit is there. Close the database, open it again and look, instead of repeating the work.

A commit that returned is on disk, unless you chose otherwise. Commits that arrive at the same time share one write to disk, so many sessions save far more per second than one. Don't hold a lock of your own while you commit, or they can't.

# MySQL

TrixDB follows MySQL 8.4: its SQL, its types and collations, its error numbers, and its network protocol.

## What works

- **Queries.** Joins, subqueries, `WITH RECURSIVE`, window functions, `GROUP_CONCAT`, `UNION`, `INTERSECT` and `EXCEPT`.
- **Writes.** `ON DUPLICATE KEY UPDATE`, `REPLACE`, `INSERT IGNORE`, updates and deletes over joins.
- **Tables.** `AUTO_INCREMENT`, foreign keys with their actions, `CHECK`, generated columns, `ENUM`, `SET`, `JSON`, `UNSIGNED`, full-text indexes, [partitions](partitions.md).
- **Programs.** Procedures, functions, triggers, events, cursors, handlers and `SIGNAL`.
- **Around it.** `SHOW`, `information_schema`, SQL modes, user variables, prepared statements.

```sql mysql
CREATE TABLE visits (page VARCHAR(40) PRIMARY KEY, times INT NOT NULL, info JSON);

INSERT INTO visits VALUES ('/home', 1, '{"lang": ["pt", "en"]}') AS new
ON DUPLICATE KEY UPDATE times = visits.times + new.times;
INSERT INTO visits VALUES ('/HOME', 1, NULL) AS new
ON DUPLICATE KEY UPDATE times = visits.times + new.times;

SELECT page, times, info->>'$.lang[0]' AS first_language FROM visits;
```

`/home` and `/HOME` are the same key, because MySQL's default collation ignores case.

## Programs

`DELIMITER` belongs to the `mysql` client and to the playground. A driver sends a whole `CREATE PROCEDURE` as one statement, without it.

```sql mysql
CREATE TABLE notes (id INT AUTO_INCREMENT PRIMARY KEY, body VARCHAR(100) NOT NULL);

DELIMITER //
CREATE PROCEDURE add_notes(IN how_many INT)
BEGIN
    DECLARE i INT DEFAULT 1;
    WHILE i <= how_many DO
        INSERT INTO notes (body) VALUES (CONCAT('Note ', i));
        SET i = i + 1;
    END WHILE;
    SELECT COUNT(*) AS notes FROM notes;
END //
DELIMITER ;

CALL add_notes(3);
```

## Errors

Errors carry MySQL's number and SQLSTATE. In Rust, ask for them:

```rust
use trixdb::{Database, DbError, Dialect, Fault, SessionConfig, render_diagnostic};

fn main() -> Result<(), DbError> {
    let db = Database::in_memory()?;
    let mut session = db.session_with(SessionConfig::mysql())?;
    session.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[])?;
    let error = session.execute("INSERT INTO t VALUES (1), (1)", &[]).unwrap_err();

    let shown = render_diagnostic(Dialect::MySql, &Fault::new(error, Default::default()));
    assert_eq!(shown.code, 1062);
    assert_eq!(shown.text, "Duplicate entry '1' for key 't.PRIMARY'");
    Ok(())
}
```

## What is missing

`JSON_TABLE`, XA transactions, `LOAD DATA`, subpartitions, and adding or reorganizing partitions. [Known limits](limits.md) has the rest.

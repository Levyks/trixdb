# Two dialects, one database

Oracle and MySQL sessions work on the same tables, at the same time. The dialect belongs to the session, not to the database.

```rust
use trixdb::{Database, DbError, SessionConfig, Value};

fn main() -> Result<(), DbError> {
    let db = Database::in_memory()?;
    let mut mysql = db.session_with(SessionConfig::mysql())?;
    let mut oracle = db.session()?;

    mysql.execute("CREATE TABLE people (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(40))", &[])?;
    mysql.execute("INSERT INTO people (name) VALUES ('Ana'), (NULL)", &[])?;

    oracle.execute("UPDATE people SET name = NVL(name, 'nobody')", &[])?;
    oracle.commit()?;

    let rows = mysql.query("SELECT name FROM people ORDER BY id DESC LIMIT 1", &[])?.into_rows()?;
    assert_eq!(rows[0].values[0], Value::Varchar("nobody".into()));
    Ok(())
}
```

That is useful when one system reads what another writes and they use different databases, or when you are moving from one to the other.

## What each session decides

| | MySQL session | Oracle session |
|---|---|---|
| Saving | After each statement, unless you start a transaction | When you commit |
| Placeholders | `?` | `:1` or `:name` |
| Empty text | Stays empty | Is `NULL` |
| Names | Case doesn't matter for tables | Unquoted names are upper case |
| Errors | Number and SQLSTATE of MySQL | `ORA-` codes |
| Repeatable reads | Within a transaction | Each statement sees what is committed |
| Procedures | MySQL's language | PL/SQL |

## What belongs to the table

A column keeps the rules it was created with. Text in a table made in MySQL compares with its MySQL collation, so `'Ana' = 'ANÁ'` there, also when an Oracle session asks. An empty text that MySQL stored stays empty. Constraints, defaults and triggers hold for everyone.

Try it in the [playground](playground): it has one session of each on the same database.

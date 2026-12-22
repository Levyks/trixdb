//! Runs the training a release build is profiled on.
//!
//! `pgo_client LIBRARY WORK_DIRECTORY` has the instrumented library train
//! itself. For its listeners that starts a second process, `pgo_client
//! MYSQL_ADDRESS TNS_ADDRESS PASSWORD`, which sends what applications do.

use std::error::Error;
use std::ffi::{CString, c_char};

use mysql_async::prelude::Queryable;
use oracle_rs::Value;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const ROWS: i64 = 5_000;
const ROUNDS: i64 = 1_500;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (mysql_address, tns_address, password) = match arguments.as_slice() {
        [library, work] => return train(library, work),
        [mysql_address, tns_address, password] => (mysql_address, tns_address, password),
        _ => return Err("usage: pgo_client LIBRARY WORK_DIRECTORY".into()),
    };
    let port =
        |address: &str| -> Result<u16> { Ok(address.parse::<std::net::SocketAddr>()?.port()) };
    mysql(port(mysql_address)?, password).await?;
    tns(port(tns_address)?, password).await
}

type Training = unsafe extern "C" fn(*const c_char, *const c_char) -> i32;

fn train(library: &str, work: &str) -> Result<()> {
    let client = std::env::current_exe()?;
    let client = CString::new(
        client
            .to_str()
            .ok_or("this program's path is not Unicode")?,
    )?;
    let work = CString::new(work)?;
    // SAFETY: the library is ours, exports the function with this signature
    // and stays loaded until the process ends, when it writes its counters.
    let status = unsafe {
        let library = Box::leak(Box::new(libloading::Library::new(library)?));
        library.get::<Training>(b"trixdb_pgo_training")?(work.as_ptr(), client.as_ptr())
    };
    if status != 0 {
        return Err("the training failed".into());
    }
    Ok(())
}

async fn mysql(port: u16, password: &str) -> Result<()> {
    let options = mysql_async::OptsBuilder::default()
        .ip_or_hostname("127.0.0.1")
        .tcp_port(port)
        .user(Some("training"))
        .pass(Some(password))
        .db_name(Some("training"));
    let mut conn = mysql_async::Conn::new(options).await?;
    conn.query_drop(
        "CREATE TABLE items (id INT PRIMARY KEY, name VARCHAR(24), v INT, \
         price DECIMAL(12,2), made DATETIME)",
    )
    .await?;
    for start in (0..ROWS).step_by(500) {
        let rows: Vec<String> = (start..start + 500)
            .map(|id| {
                format!(
                    "({id}, 'item {id}', {}, {id}.25, '2024-05-01 10:00:00')",
                    id % 97
                )
            })
            .collect();
        conn.query_drop(format!("INSERT INTO items VALUES {}", rows.join(", ")))
            .await?;
    }
    for round in 0..ROUNDS {
        let id = round * 7919 % (ROWS - 100);
        let columns = "SELECT id, name, v, price, made FROM items";
        let mut found: Vec<mysql_async::Row> =
            conn.exec(format!("{columns} WHERE id = ?"), (id,)).await?;
        found.extend(
            conn.query::<mysql_async::Row, _>(format!("{columns} WHERE id = {id}"))
                .await?,
        );
        found.extend(
            conn.exec::<mysql_async::Row, _, _>(
                format!("{columns} WHERE id BETWEEN ? AND ?"),
                (id, id + 99),
            )
            .await?,
        );
        if found.len() != 102 {
            return Err(format!("MySQL returned {} rows", found.len()).into());
        }
        conn.exec_drop("UPDATE items SET v = v + 1 WHERE id = ?", (id,))
            .await?;
        conn.exec_drop(
            "INSERT INTO items (id, name, v, price, made) VALUES (?, ?, ?, ?, ?)",
            (ROWS + round, "new item", 1, "1.50", "2024-05-01 10:00:00"),
        )
        .await?;
    }
    conn.disconnect().await?;
    Ok(())
}

async fn tns(port: u16, password: &str) -> Result<()> {
    let config = oracle_rs::Config::new("127.0.0.1", port, "TRIXDB", "training", password);
    let conn = oracle_rs::Connection::connect_with_config(config).await?;
    conn.execute(
        "CREATE TABLE parts (id NUMBER PRIMARY KEY, name VARCHAR2(24), v NUMBER, \
         price NUMBER(12,2), made TIMESTAMP)",
        &[],
    )
    .await?;
    for start in (0..ROWS).step_by(500) {
        let rows: Vec<String> = (start..start + 500)
            .map(|id| {
                format!(
                    "SELECT {id}, 'part {id}', {}, {id}.25, TIMESTAMP '2024-05-01 10:00:00' \
                     FROM DUAL",
                    id % 97
                )
            })
            .collect();
        conn.execute(
            &format!("INSERT INTO parts {}", rows.join(" UNION ALL ")),
            &[],
        )
        .await?;
    }
    conn.commit().await?;
    for round in 0..ROUNDS {
        let id = round * 7919 % (ROWS - 100);
        let columns = "SELECT id, name, v, price, made FROM parts";
        let mut found = 0;
        for (sql, binds) in [
            (format!("{columns} WHERE id = :1"), vec![Value::Integer(id)]),
            (format!("{columns} WHERE id = {id}"), vec![]),
            (
                format!("{columns} WHERE id BETWEEN :1 AND :2"),
                vec![Value::Integer(id), Value::Integer(id + 98)],
            ),
        ] {
            found += conn.query(&sql, &binds).await?.rows.len();
        }
        if found != 101 {
            return Err(format!("Oracle returned {found} rows").into());
        }
        conn.execute(
            "UPDATE parts SET v = v + 1 WHERE id = :1",
            &[Value::Integer(id)],
        )
        .await?;
        conn.execute(
            "INSERT INTO parts (id, name, v, price) VALUES (:1, :2, :3, :4)",
            &[
                Value::Integer(ROWS + round),
                Value::String("new part".into()),
                Value::Integer(1),
                Value::Integer(2),
            ],
        )
        .await?;
        conn.commit().await?;
    }
    conn.close().await?;
    Ok(())
}

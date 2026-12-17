//! One durable database behind both listeners at once, with real clients. No
//! vendor has such a product, so each half is judged by its own vendor's rules
//! and the combination by what both have to agree on: one committed state, one
//! set of constraints, one stored value.
#![cfg(all(feature = "tns", feature = "mysql", feature = "redb"))]

use mysql_async::prelude::*;
use trixdb::Database;

const PASSWORD: &str = "shop-pw";

struct World {
    dir: tempfile::TempDir,
    served: Option<Served>,
}

struct Served {
    db: Database,
    tns: trixdb::TnsHandle,
    mysql: trixdb::MysqlHandle,
}

impl World {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        {
            let db = Database::open(dir.path().join("db")).unwrap();
            let mut owner = db.session().unwrap();
            for sql in [
                format!("CREATE USER shop IDENTIFIED BY \"{PASSWORD}\""),
                "GRANT DBA TO shop".to_string(),
            ] {
                owner.execute(&sql, &[]).unwrap();
            }
        }
        let mut world = Self { dir, served: None };
        world.open().await;
        world
    }

    async fn open(&mut self) {
        let db = Database::open(self.dir.path().join("db")).unwrap();
        let tns = db.serve_tns("127.0.0.1:0").await.unwrap();
        let mysql = db.serve_mysql("127.0.0.1:0").await.unwrap();
        self.served = Some(Served { db, tns, mysql });
    }

    /// Stop both listeners, close the file and open it again.
    async fn restart(&mut self) {
        let Served { db, tns, mysql } = self.served.take().unwrap();
        tns.stop().await;
        mysql.stop().await;
        drop(db);
        self.open().await;
    }

    async fn oracle(&self) -> Oracle {
        let port = self.served.as_ref().unwrap().tns.local_addr().port();
        let config = oracle_rs::Config::new("127.0.0.1", port, "TRIXDB", "shop", PASSWORD);
        Oracle(oracle_rs::Connection::connect_with_config(config).await.unwrap())
    }

    async fn mysql(&self) -> Mysql {
        let port = self.served.as_ref().unwrap().mysql.local_addr().port();
        let options = mysql_async::OptsBuilder::default()
            .ip_or_hostname("127.0.0.1")
            .tcp_port(port)
            .user(Some("shop"))
            .pass(Some(PASSWORD))
            .db_name(Some("shop"));
        Mysql(mysql_async::Conn::new(options).await.unwrap())
    }
}

struct Oracle(oracle_rs::Connection);

impl Oracle {
    async fn run(&self, sql: &str) {
        self.0
            .execute(sql, &[])
            .await
            .unwrap_or_else(|error| panic!("oracle `{sql}`: {error}"));
    }

    async fn fails(&self, sql: &str) -> String {
        match self.0.execute(sql, &[]).await {
            Ok(_) => panic!("oracle `{sql}` should have failed"),
            Err(error) => error.to_string(),
        }
    }

    /// Rows as text, NULL as `-`.
    async fn rows(&self, sql: &str) -> Vec<String> {
        let result = self
            .0
            .query(sql, &[])
            .await
            .unwrap_or_else(|error| panic!("oracle `{sql}`: {error}"));
        result
            .rows
            .iter()
            .map(|row| {
                (0..result.columns.len())
                    .map(|column| match row.get(column) {
                        Some(value) if !value.is_null() => value.to_string(),
                        _ => "-".to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect()
    }
}

struct Mysql(mysql_async::Conn);

impl Mysql {
    async fn run(&mut self, sql: &str) {
        self.0
            .query_drop(sql)
            .await
            .unwrap_or_else(|error| panic!("mysql `{sql}`: {error}"));
    }

    async fn fails(&mut self, sql: &str) -> u16 {
        match self.0.query_drop(sql).await {
            Ok(()) => panic!("mysql `{sql}` should have failed"),
            Err(mysql_async::Error::Server(error)) => error.code,
            Err(error) => panic!("mysql `{sql}`: {error}"),
        }
    }

    async fn rows(&mut self, sql: &str) -> Vec<String> {
        let rows: Vec<mysql_async::Row> = self
            .0
            .query(sql)
            .await
            .unwrap_or_else(|error| panic!("mysql `{sql}`: {error}"));
        rows.into_iter()
            .map(|row| {
                row.unwrap()
                    .into_iter()
                    .map(|value| match value {
                        mysql_async::Value::NULL => "-".to_string(),
                        mysql_async::Value::Bytes(bytes) => {
                            String::from_utf8_lossy(&bytes).into_owned()
                        }
                        other => other.as_sql(true).trim_matches('\'').to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn explore() {
    let mut world = World::new().await;
    {
        let o = world.oracle().await;
        let mut m = world.mysql().await;
        m.run("CREATE TABLE mv (id INT PRIMARY KEY, t VARCHAR(20), b VARBINARY(8), d DECIMAL(38,10), ts DATETIME(6), big BIGINT UNSIGNED, f DOUBLE, dt DATE)").await;
        m.run("INSERT INTO mv VALUES (1, '', X'00FF', 1234567890123456789012345678.0123456789, '2024-02-29 23:59:59.123456', 18446744073709551615, 0.1, '2024-02-29')").await;
        m.run("INSERT INTO mv VALUES (2, 'á ', X'', -0.0000000001, '1000-01-01', 0, -1.5, '9999-12-31')").await;
        println!("O mv {:#?}", o.rows("SELECT id, t, LENGTH(t), RAWTOHEX(b), d, TO_CHAR(ts, 'YYYY-MM-DD HH24:MI:SS.FF6'), big, f, TO_CHAR(dt,'YYYY-MM-DD') FROM mv ORDER BY id").await);
        println!("O nul {:?}", o.rows("SELECT id FROM mv WHERE t IS NULL").await);
        o.run("CREATE TABLE ov (id NUMBER PRIMARY KEY, t VARCHAR2(20), r RAW(8), n NUMBER, ts TIMESTAMP(6), tz TIMESTAMP WITH TIME ZONE, dt DATE, c CHAR(4))").await;
        o.run("INSERT INTO ov VALUES (1, '', HEXTORAW('00FF'), 1234567890123456789012345678.0123456789, TIMESTAMP '2024-02-29 23:59:59.123456', TIMESTAMP '2024-02-29 12:00:00 +05:30', DATE '2024-02-29', 'ab')").await;
        o.run("COMMIT").await;
        println!("M ov {:#?}", m.rows("SELECT id, t, LENGTH(t), HEX(r), n, ts, tz, dt, c, LENGTH(c) FROM ov").await);
        m.run("UPDATE ov SET t = '' WHERE id = 1").await;
        println!("M after '' {:?}", m.rows("SELECT t IS NULL, LENGTH(t) FROM ov").await);
        println!("O after '' {:?}", o.rows("SELECT NVL(t, 'null'), LENGTH(t) FROM ov").await);
        println!("M describe ov {:#?}", m.rows("SHOW CREATE TABLE ov").await);
        println!("O cols mv {:#?}", o.rows("SELECT column_name, data_type, data_length, data_precision, data_scale, nullable FROM user_tab_columns WHERE table_name = 'MV' ORDER BY column_id").await);
    }
    world.restart().await;
    let o = world.oracle().await;
    println!("O mv again {:?}", o.rows("SELECT id, t, LENGTH(t) FROM mv ORDER BY id").await);
}

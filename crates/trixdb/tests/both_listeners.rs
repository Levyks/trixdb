//! One durable database behind both listeners at once, with real clients. No
//! vendor has such a product, so each half is judged by its own vendor's rules
//! and the combination by what both have to agree on: one committed state, one
//! set of constraints, one stored value.
#![cfg(all(feature = "tns", feature = "mysql", feature = "redb"))]

use mysql_async::prelude::*;
use oracle_thin::ValueRef;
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

    /// Stop both listeners, close the file and open it again. The shutdown
    /// waits for the listeners' engine workers: an immediate stop can return
    /// while one still holds the database, which then cannot be reopened.
    async fn restart(&mut self) {
        let Served { db, tns, mysql } = self.served.take().unwrap();
        let grace = std::time::Duration::from_secs(10);
        let tns = tns.shutdown(grace).await.unwrap();
        assert_eq!(tns.outstanding_workers, 0, "TNS workers settled");
        let mysql = mysql.shutdown(grace).await;
        assert_eq!(mysql.outstanding_workers, 0, "MySQL workers settled");
        drop(db);
        self.open().await;
    }

    async fn oracle(&self) -> Oracle {
        let port = self.served.as_ref().unwrap().tns.local_addr().port();
        let config = oracle_thin::Config::new("127.0.0.1", port, "TRIXDB", "shop", PASSWORD);
        Oracle(oracle_thin::Connection::connect_with(config).await.unwrap())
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

struct Oracle(oracle_thin::Connection);

impl Oracle {
    async fn run(&self, sql: &str) {
        self.0
            .execute(sql, ())
            .await
            .unwrap_or_else(|error| panic!("oracle `{sql}`: {error}"));
    }

    async fn fails(&self, sql: &str) -> String {
        match self.0.execute(sql, ()).await {
            Ok(_) => panic!("oracle `{sql}` should have failed"),
            Err(error) => error.to_string(),
        }
    }

    /// Rows as text, NULL as `-`.
    async fn rows(&self, sql: &str) -> Vec<String> {
        let result = self
            .0
            .query(sql, ())
            .await
            .unwrap_or_else(|error| panic!("oracle `{sql}`: {error}"));
        result
            .iter()
            .map(|row| {
                row.values()
                    .map(|value| match value.unwrap() {
                        ValueRef::Null => "-".to_string(),
                        ValueRef::String(text) => text.to_string(),
                        ValueRef::Number(number) => number.to_string(),
                        ValueRef::Float(number) => number.to_string(),
                        other => panic!("oracle `{sql}`: {other:?}"),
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

/// The wire session must report and enforce SERIALIZABLE, while an
/// autocommit SELECT remains a nonlocking read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mysql_serializable_wire_reads_hold_locks_until_commit() {
    let world = World::new().await;
    let mut reader = world.mysql().await;
    let mut writer = world.mysql().await;
    writer
        .run("CREATE TABLE serial_wire (id INT PRIMARY KEY, n INT NOT NULL)")
        .await;
    writer.run("INSERT INTO serial_wire VALUES (1, 0)").await;
    writer.run("SET SESSION innodb_lock_wait_timeout = 1").await;
    reader
        .run("SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE")
        .await;
    assert_eq!(
        reader.rows("SELECT @@transaction_isolation").await,
        ["SERIALIZABLE"]
    );
    assert_eq!(
        reader.rows("SELECT n FROM serial_wire WHERE id = 1").await,
        ["0"]
    );
    writer
        .run("UPDATE serial_wire SET n = 1 WHERE id = 1")
        .await;
    reader.run("START TRANSACTION").await;
    assert_eq!(
        reader.rows("SELECT n FROM serial_wire WHERE id = 1").await,
        ["1"]
    );
    assert_eq!(
        writer
            .fails("UPDATE serial_wire SET n = 2 WHERE id = 1")
            .await,
        1205
    );
    reader.run("COMMIT").await;
    writer
        .run("UPDATE serial_wire SET n = 2 WHERE id = 1")
        .await;
    assert_eq!(
        reader.rows("SELECT n FROM serial_wire WHERE id = 1").await,
        ["2"]
    );
}

/// What one side stores the other reads back exactly, before and after the
/// file is closed. Empty text stays what its writer stored: MySQL's is a value
/// of length zero, which the Oracle protocol has no way to send but as NULL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn values_keep_their_stored_domain() {
    let mut world = World::new().await;
    let mut m = world.mysql().await;
    m.run(
        "CREATE TABLE mv (id INT PRIMARY KEY, t VARCHAR(20), b VARBINARY(8), d DECIMAL(38,10), \
         ts DATETIME(6), big BIGINT UNSIGNED, f DOUBLE, dt DATE)",
    )
    .await;
    m.run(
        "INSERT INTO mv VALUES (1, '', X'00FF', 1234567890123456789012345678.0123456789, \
         '2024-02-29 23:59:59.123456', 18446744073709551615, 0.1, '2024-02-29')",
    )
    .await;
    m.run(
        "INSERT INTO mv VALUES (2, '\u{e1} ', NULL, -0.0000000001, '1000-01-01', 0, -1.5, \
         '9999-12-31')",
    )
    .await;
    let o = world.oracle().await;
    o.run(
        "CREATE TABLE ov (id NUMBER PRIMARY KEY, t VARCHAR2(20), r RAW(8), n NUMBER, \
         ts TIMESTAMP(6), dt DATE, c CHAR(4))",
    )
    .await;
    o.run(
        "INSERT INTO ov VALUES (1, '', HEXTORAW('00FF'), \
         1234567890123456789012345678.0123456789, TIMESTAMP '2024-02-29 23:59:59.123456', \
         TO_DATE('2024-02-29 13:14:15', 'YYYY-MM-DD HH24:MI:SS'), 'ab')",
    )
    .await;
    o.run("COMMIT").await;
    drop(o);
    drop(m);

    for reopened in [false, true] {
        if reopened {
            world.restart().await;
        }
        let o = world.oracle().await;
        let mut m = world.mysql().await;
        assert_eq!(
            o.rows(
                "SELECT id, t, LENGTH(t), RAWTOHEX(b), d, \
                 TO_CHAR(ts, 'YYYY-MM-DD HH24:MI:SS.FF6'), big, f, TO_CHAR(dt, 'YYYY-MM-DD') \
                 FROM mv ORDER BY id"
            )
            .await,
            [
                "1|-|0|00FF|1234567890123456789012345678.0123456789|\
                 2024-02-29 23:59:59.123456|18446744073709551615|0.1|2024-02-29",
                "2|\u{e1} |2|-|-0.0000000001|1000-01-01 00:00:00.000000|0|-1.5|9999-12-31",
            ],
            "reopened: {reopened}"
        );
        assert_eq!(
            m.rows("SELECT t IS NULL, HEX(r), n, ts, dt, c FROM ov")
                .await,
            ["1|00FF|1234567890123456789012345678.0123456789|\
              2024-02-29 23:59:59.123456|2024-02-29 13:14:15|ab"],
            "reopened: {reopened}"
        );
        // A write through the other side leaves the columns it does not name.
        o.run("UPDATE mv SET f = f WHERE id = 1").await;
        o.run("COMMIT").await;
        assert_eq!(
            m.rows("SELECT t IS NULL, LENGTH(t) FROM mv WHERE id = 1")
                .await,
            ["0|0"]
        );
    }
}

/// A trigger runs in the language of its author whichever side fires it, and
/// its failure undoes the whole statement on either side.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn triggers_run_for_both_sides() {
    let mut world = World::new().await;
    {
        let o = world.oracle().await;
        let mut m = world.mysql().await;
        o.run("CREATE TABLE audit_log (what VARCHAR2(60))").await;
        o.run("CREATE TABLE orders (id NUMBER PRIMARY KEY, qty NUMBER, note VARCHAR2(30))")
            .await;
        o.run(
            "CREATE OR REPLACE TRIGGER orders_o BEFORE INSERT ON orders FOR EACH ROW \
             BEGIN \
               IF :NEW.qty < 0 THEN RAISE_APPLICATION_ERROR(-20001, 'bad quantity'); END IF; \
               :NEW.note := NVL(:NEW.note, 'none') || '/o'; \
               INSERT INTO audit_log VALUES ('oracle ' || :NEW.id); \
             END;",
        )
        .await;
        m.run(
            "CREATE TRIGGER orders_m AFTER INSERT ON orders FOR EACH ROW \
             INSERT INTO audit_log VALUES (CONCAT('mysql ', NEW.id, IF(NEW.qty > 5, ' big', '')))",
        )
        .await;
    }
    for (reopened, base) in [(false, 0), (true, 10)] {
        if reopened {
            world.restart().await;
        }
        let o = world.oracle().await;
        let mut m = world.mysql().await;
        o.run(&format!(
            "INSERT INTO orders (id, qty) VALUES ({}, 1)",
            base + 1
        ))
        .await;
        o.run("COMMIT").await;
        m.run(&format!(
            "INSERT INTO orders (id, qty, note) VALUES ({}, 6, 'n')",
            base + 2
        ))
        .await;
        let log = format!(
            "SELECT what FROM audit_log WHERE what LIKE '% {}%' OR what LIKE '% {}%' ORDER BY what",
            base + 1,
            base + 2
        );
        let expected = [
            format!("mysql {}", base + 1),
            format!("mysql {} big", base + 2),
            format!("oracle {}", base + 1),
            format!("oracle {}", base + 2),
        ];
        assert_eq!(o.rows(&log).await, expected);
        assert_eq!(m.rows(&log).await, expected);
        assert_eq!(
            o.rows(&format!(
                "SELECT note FROM orders WHERE id > {base} ORDER BY id"
            ))
            .await,
            ["none/o", "n/o"]
        );

        let before = m.rows("SELECT COUNT(*) FROM audit_log").await;
        m.fails(&format!(
            "INSERT INTO orders (id, qty) VALUES ({}, 1), ({}, -1)",
            base + 3,
            base + 4
        ))
        .await;
        let error = o
            .fails(&format!(
                "INSERT INTO orders (id, qty) VALUES ({}, -1)",
                base + 5
            ))
            .await;
        assert!(error.contains("20001"), "{error}");
        o.run("ROLLBACK").await;
        assert_eq!(m.rows("SELECT COUNT(*) FROM audit_log").await, before);
        assert_eq!(
            m.rows(&format!(
                "SELECT COUNT(*) FROM orders WHERE id > {}",
                base + 2
            ))
            .await,
            ["0"]
        );
    }
}

/// One committed state: uncommitted work of either side is invisible to the
/// other, and both run into the same constraints and the same locks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_transaction_system_serves_both() {
    let world = World::new().await;
    let o = world.oracle().await;
    let mut m = world.mysql().await;
    m.run("CREATE TABLE parent (id INT PRIMARY KEY, name VARCHAR(20) UNIQUE)")
        .await;
    m.run(
        "CREATE TABLE child (id INT PRIMARY KEY, parent_id INT NOT NULL, \
         FOREIGN KEY (parent_id) REFERENCES parent (id))",
    )
    .await;
    m.run("INSERT INTO parent VALUES (1, 'one'), (2, 'two')")
        .await;

    o.run("INSERT INTO parent VALUES (3, 'three')").await;
    assert_eq!(m.rows("SELECT COUNT(*) FROM parent").await, ["2"]);
    o.run("COMMIT").await;
    assert_eq!(m.rows("SELECT COUNT(*) FROM parent").await, ["3"]);

    m.run("START TRANSACTION").await;
    m.run("INSERT INTO parent VALUES (4, 'four')").await;
    assert_eq!(o.rows("SELECT COUNT(*) FROM parent").await, ["3"]);
    m.run("ROLLBACK").await;

    assert_eq!(
        m.fails("INSERT INTO parent VALUES (5, 'three')").await,
        1062
    );
    let error = o.fails("INSERT INTO parent VALUES (5, 'one')").await;
    assert!(error.contains("ORA-00001"), "{error}");
    assert_eq!(m.fails("INSERT INTO child VALUES (1, 9)").await, 1452);
    let error = o.fails("INSERT INTO child VALUES (1, 9)").await;
    assert!(error.contains("ORA-02291"), "{error}");

    // A child on one side keeps the parent on the other.
    m.run("INSERT INTO child VALUES (1, 1)").await;
    let error = o.fails("DELETE FROM parent WHERE id = 1").await;
    assert!(error.contains("ORA-02292"), "{error}");
    o.run("INSERT INTO child VALUES (2, 2)").await;
    o.run("COMMIT").await;
    assert_eq!(m.fails("DELETE FROM parent WHERE id = 2").await, 1451);

    // A row locked on one side is busy on the other, in its own words.
    m.run("START TRANSACTION").await;
    m.run("UPDATE parent SET name = 'uno' WHERE id = 1").await;
    let error = o
        .fails("SELECT id FROM parent WHERE id = 1 FOR UPDATE NOWAIT")
        .await;
    assert!(error.contains("ORA-00054"), "{error}");
    m.run("COMMIT").await;
    o.run("UPDATE parent SET name = 'due' WHERE id = 2").await;
    assert_eq!(
        m.fails("SELECT id FROM parent WHERE id = 2 FOR UPDATE NOWAIT")
            .await,
        3572
    );
    o.run("COMMIT").await;
    for names in [
        o.rows("SELECT name FROM parent ORDER BY id").await,
        m.rows("SELECT name FROM parent ORDER BY id").await,
    ] {
        assert_eq!(names, ["uno", "due", "three"]);
    }
}

/// A parent deleted on one side while the other adds its child: whichever
/// commits first, no child is left without a parent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_foreign_key_race_leaves_no_orphan() {
    let world = World::new().await;
    {
        let mut m = world.mysql().await;
        m.run("CREATE TABLE parent (id INT PRIMARY KEY)").await;
        m.run(
            "CREATE TABLE child (id INT PRIMARY KEY, parent_id INT, \
             FOREIGN KEY (parent_id) REFERENCES parent (id))",
        )
        .await;
        for id in 0..40 {
            m.run(&format!("INSERT INTO parent VALUES ({id})")).await;
        }
    }
    let o = world.oracle().await;
    let mut m = world.mysql().await;
    let deletes = async {
        for id in 0..40 {
            let sql = format!("DELETE FROM parent WHERE id = {id}");
            match o.0.execute(&sql, ()).await {
                Ok(_) => o.run("COMMIT").await,
                Err(_) => o.run("ROLLBACK").await,
            }
        }
    };
    let inserts = async {
        for id in 0..40 {
            let _ =
                m.0.query_drop(format!("INSERT INTO child VALUES ({id}, {id})"))
                    .await;
        }
    };
    tokio::join!(deletes, inserts);
    let mut m = world.mysql().await;
    assert_eq!(
        m.rows(
            "SELECT COUNT(*) FROM child c LEFT JOIN parent p ON p.id = c.parent_id \
             WHERE p.id IS NULL"
        )
        .await,
        ["0"]
    );
    let kept = m.rows("SELECT COUNT(*) FROM parent").await;
    let children = m.rows("SELECT COUNT(*) FROM child").await;
    assert_eq!(kept, children, "every parent either went or has its child");
}

/// Definitions made on one side change under the other: names, cached
/// statements and grants follow at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn definitions_change_under_the_other_side() {
    let mut world = World::new().await;
    {
        let o = world.oracle().await;
        let mut m = world.mysql().await;
        m.run("CREATE TABLE `Mixed Case` (`Id` INT PRIMARY KEY, `select` INT)")
            .await;
        m.run("INSERT INTO `Mixed Case` VALUES (1, 2)").await;
        assert_eq!(
            o.rows("SELECT \"ID\", \"SELECT\" FROM \"MIXED CASE\"")
                .await,
            ["1|2"]
        );
        o.run("CREATE TABLE t (a NUMBER)").await;
        o.run("INSERT INTO t VALUES (1)").await;
        o.run("COMMIT").await;
        let read = "SELECT * FROM t";
        assert_eq!(m.rows(read).await, ["1"]);
        assert_eq!(o.rows(read).await, ["1"]);
        m.run("ALTER TABLE t ADD COLUMN b INT NOT NULL DEFAULT 7")
            .await;
        assert_eq!(o.rows(read).await, ["1|7"]);
        o.run("ALTER TABLE t DROP COLUMN a").await;
        assert_eq!(m.rows(read).await, ["7"]);
        o.run("DROP TABLE t").await;
        m.run("CREATE TABLE t (z VARCHAR(5))").await;
        m.run("INSERT INTO t VALUES ('new')").await;
        assert_eq!(o.rows(read).await, ["new"]);
        o.run("CREATE VIEW v AS SELECT z || '!' AS z FROM t").await;
        m.run("CREATE VIEW w AS SELECT CONCAT(z, '?') AS z, 1 || 0 AS b FROM t")
            .await;
    }
    for reopened in [false, true] {
        if reopened {
            world.restart().await;
        }
        let o = world.oracle().await;
        let mut m = world.mysql().await;
        // `||` joins text in the Oracle view and is a disjunction in MySQL's,
        // for both readers.
        assert_eq!(m.rows("SELECT z FROM v").await, ["new!"]);
        assert_eq!(o.rows("SELECT z FROM v").await, ["new!"]);
        assert_eq!(m.rows("SELECT z, b FROM w").await, ["new?|1"]);
        assert_eq!(o.rows("SELECT z, b FROM w").await, ["new?|1"]);
    }
}

//! Comments before a statement never change what it does.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use crate::support;

use support::rows;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig};

const PARTITIONED: &str = "CREATE TABLE sales (id NUMBER PRIMARY KEY, at TIMESTAMP NOT NULL)
PARTITION BY RANGE (at) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))
(PARTITION p0 VALUES LESS THAN (TIMESTAMP '2026-01-01 00:00:00'))";

#[test]
fn every_kind_of_statement_accepts_leading_comments() {
    for comment in [
        "-- BEGIN; a note\n",
        "/* CREATE; a note */ ",
        "\n-- a\n/* b */\n-- c\n",
    ] {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        let mut run = |sql: &str| {
            let sql = format!("{comment}{sql}");
            session
                .execute(&sql, &[])
                .unwrap_or_else(|error| panic!("{sql}: {error}"))
        };
        run(PARTITIONED);
        run("CREATE SEQUENCE seq START WITH 5 INCREMENT BY 1");
        run("CREATE USER bob IDENTIFIED BY secret");
        run("ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY'");
        run("INSERT INTO sales VALUES (1, TIMESTAMP '2026-01-15 10:00:00')");
        run("BEGIN UPDATE sales SET id = 2; END;");
        run("COMMIT");
        assert_eq!(
            rows(run("SELECT id FROM sales; -- the end")),
            [[Value::Int64(2)]]
        );
    }
}


use trixdb_sql::EngineExt as _;

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::{Engine, Session, SessionConfig, prepared::Outcome};
fn q(s: &mut Session, sql: &str) {
    let res: Result<String, trixdb_core::DbError> = (|| {
        let e = s.execute(sql, &[])?;
        match e.outcome {
            Outcome::Rows(rows) => Ok(format!(
                "{:?}",
                rows.into_rows()?
                    .into_iter()
                    .map(|r| r.values)
                    .collect::<Vec<_>>()
            )),
            _ => Ok("ok".to_owned()),
        }
    })();
    match res {
        Ok(v) => println!("{sql} => {v}"),
        Err(e) => println!(
            "{sql} => ERR {:?} code={}",
            e,
            trixdb_sql::oracle::code(&e)
        ),
    }
}
fn run(e: &Engine) {
    let mut s = e.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE a (id INTEGER PRIMARY KEY, k INTEGER)",
        "INSERT INTO a VALUES(1,1),(2,2),(3,1)",
        "COMMIT",
        "SELECT TRUNC(123,-1), TRUNC(-123,-2), TRUNC(123.4,-1) FROM dual",
        "SELECT TRUNC(2.3,NULL),TRUNC(123,NULL) FROM dual",
        "SELECT 1 FROM dual WHERE EXISTS(SELECT COUNT(*) FROM a WHERE id=0)",
        "SELECT 1 FROM dual WHERE NOT EXISTS(SELECT COUNT(*) FROM a WHERE id=0)",
        "SELECT COUNT(*) FROM a WHERE id=0",
        "SELECT (SELECT id FROM a) FROM dual",
        "SELECT CASE WHEN 1=1 THEN 7 ELSE (SELECT id FROM a) END FROM dual",
        "SELECT COALESCE(7, (SELECT id FROM a)) FROM dual",
        "SELECT (SELECT NULL FROM dual) FROM dual",
        "SELECT id, (SELECT MAX(b.id) FROM a b WHERE b.k=x.k) FROM a x ORDER BY id",
        "SELECT id FROM a x WHERE EXISTS(SELECT 1 FROM a b WHERE b.k=x.id) ORDER BY id",
        "SELECT id, rownum FROM a WHERE rownum > 1",
        "SELECT LEVEL FROM dual CONNECT BY LEVEL <= 4",
        "SELECT DISTINCT k AS val FROM a ORDER BY a.k",
        "SELECT TRUNC(TIMESTAMP '2025-01-01 12:34:56','HH24') FROM dual",
        "CREATE TABLE date_pk (dt DATE PRIMARY KEY, n INTEGER)",
        "INSERT INTO date_pk VALUES (DATE '2025-01-01',1)",
        "INSERT INTO date_pk VALUES (TIMESTAMP '2025-01-01 12:34:56',1)",
        "CREATE TABLE d(dt DATE, n INTEGER PRIMARY KEY)",
        "INSERT INTO d VALUES (TIMESTAMP '2025-01-01 12:34:56',1)",
        "COMMIT",
        "SELECT n FROM d WHERE dt=TIMESTAMP '2025-01-01 12:34:56.5'",
        "SELECT n FROM d WHERE dt<TIMESTAMP '2025-01-01 12:34:56.5'",
        "SELECT n FROM d WHERE dt>=TIMESTAMP '2025-01-01 12:34:56.5'",
        "SELECT n FROM d WHERE dt=TIMESTAMP '2025-01-01 12:34:56.5' OR 1=0",
        "SELECT n FROM d WHERE dt<TIMESTAMP '2025-01-01 12:34:56.5' OR 1=0",
        "SELECT n FROM d WHERE dt>=TIMESTAMP '2025-01-01 12:34:56.5' OR 1=0",
        "SELECT * FROM d",
        "CREATE INDEX idx_dt ON d(dt)",
        "SELECT n FROM d WHERE dt=TIMESTAMP '2025-01-01 12:34:56.5'",
        "SELECT n FROM d WHERE dt<TIMESTAMP '2025-01-01 12:34:56.5'",
        "CREATE TABLE qd (id INTEGER PRIMARY KEY, dt DATE)",
        "CREATE INDEX idx_qd ON qd(dt)",
        "INSERT INTO qd VALUES (1, TIMESTAMP '2025-01-01 12:34:56')",
        "COMMIT",
        "SELECT * FROM qd",
        "SELECT username,user_id FROM user_users",
        "CREATE TABLE aaa.z(id INTEGER)",
        "SELECT username,user_id FROM user_users",
        "CREATE TABLE constraints_test(id INT PRIMARY KEY, email VARCHAR2(40) DEFAULT 'a')",
        "CREATE UNIQUE INDEX email_ix ON constraints_test(email)",
        "SELECT constraint_name,constraint_type FROM user_constraints WHERE table_name='CONSTRAINTS_TEST'",
        "CREATE VIEW v_probe AS SELECT id FROM a",
        "SELECT column_name FROM user_tab_columns WHERE table_name='V_PROBE'",
        "SELECT SYS_CONTEXT('USERENV','SESSION_USER') FROM dual",
        "SELECT 1 AS k FROM dual UNION ALL SELECT 2 FROM dual",
        "WITH b AS (SELECT 1 AS x FROM dual) SELECT x FROM b",
        "SELECT COUNT(*) OVER() FROM a",
        "SELECT id FROM a ORDER BY 0",
    ] {
        q(&mut s, sql);
    }
    let mut m = e.session(SessionConfig::mysql());
    for sql in [
        "SELECT TABLE_NAME FROM information_schema.VIEWS",
        "SELECT TABLE_NAME, COLUMN_NAME FROM information_schema.COLUMNS WHERE TABLE_NAME='V_PROBE' OR TABLE_NAME='v_probe'",
        "SHOW CREATE TABLE constraints_test",
        "CREATE TABLE mysql_dt(id INTEGER PRIMARY KEY,d DATE, t datetime(6))",
        "INSERT INTO mysql_dt VALUES(1,'2022-04-05 18:30:31','2022-04-05 18:30:31.123456')",
        "SELECT d,t FROM mysql_dt",
        "SELECT COLUMN_NAME,DATA_TYPE FROM information_schema.columns WHERE table_name='mysql_dt'",
        "SHOW CREATE TABLE mysql_dt",
        "SELECT TRUNC(123,-1) FROM a WHERE id=1",
        "SELECT LEVEL FROM a CONNECT BY LEVEL <= 1",
    ] {
        q(&mut m, sql);
    }
    let mut conf = SessionConfig::oracle();
    conf.operator_budget_bytes = 4096;
    let mut small = e.session(conf);
    q(
        &mut small,
        "SELECT LEVEL FROM dual CONNECT BY LEVEL <= 1000 FETCH FIRST 1 ROW ONLY",
    );
    q(&mut s, "COMMIT");
    let stmt = s.prepare("SELECT TRUNC(:1, -1) FROM dual");
    if let Ok(st) = stmt {
        let r = s.execute_prepared(&st, &[Value::Int64(123)]).unwrap();
        if let Outcome::Rows(rows) = r.outcome {
            println!("trunc bind => {:?}", rows.into_rows());
        }
    }
}
#[test]
fn audit() {
    println!("RAM");
    run(&Engine::in_memory().unwrap());
    println!("FILE");
    let d = tempfile::tempdir().unwrap();
    run(&Engine::open(d.path()).unwrap());
}
#[test]
fn decimals() {
    let e = Engine::in_memory().unwrap();
    let mut s = e.session(SessionConfig::oracle());
    q(&mut s, "SELECT TRUNC(1.1,30) FROM dual");
}


use trixdb_sql::EngineExt as _;

use oracle_rs::{Config, Connection};
use trixdb::{Database, DbError, ExecResult, Session, Value};
async fn show(s: &mut Session, sql: &str, args: &[Value]) {
    print!("{sql} {args:?} => ");
    match s.execute(sql, args).await {
        Ok(ExecResult::Rows(r)) => println!(
            "{:?}",
            r.into_rows()
                .into_iter()
                .map(|r| r.values)
                .collect::<Vec<_>>()
        ),
        Ok(ExecResult::Affected(n)) => println!("affected {n}"),
        Err(e) => println!("error {e}"),
    }
}
async fn check(db: &Database) -> Result<(), DbError> {
    let mut a = db.oracle_session();
    let mut b = db.oracle_session();
    for sql in [
        "CREATE TABLE nums(id NUMBER PRIMARY KEY)",
        "INSERT INTO nums VALUES(1)",
        "SELECT id FROM nums WHERE id=1.0",
        "SELECT id FROM nums WHERE id+0=1.0",
        "INSERT INTO nums VALUES(1.0)",
        "SELECT id FROM nums",
        "CREATE TABLE prices(id INTEGER PRIMARY KEY, p NUMBER(5,2))",
        "INSERT INTO prices VALUES(1,1.23)",
        "SELECT id FROM prices WHERE p=1.234",
        "CREATE INDEX pi ON prices(p)",
        "SELECT id FROM prices WHERE p=1.234",
        "SELECT id FROM prices WHERE p<1.234",
        "SELECT id FROM prices WHERE p+0<1.234",
        "CREATE TABLE flags(id INTEGER PRIMARY KEY, v INTEGER DEFAULT 42, a INTEGER, b INTEGER, UNIQUE(a,b))",
        "INSERT INTO flags VALUES(1,NULL,1,NULL)",
        "INSERT INTO flags VALUES(2,NULL,1,NULL)",
        "SELECT id,v FROM flags",
        "CREATE SEQUENCE s START WITH 1",
        "SELECT s.nextval FROM flags",
        "SELECT s.nextval,s.nextval FROM dual",
        "CREATE TABLE t(id INTEGER PRIMARY KEY, k INTEGER)",
        "INSERT INTO t VALUES(1,10)",
        "COMMIT",
        "INSERT INTO t VALUES(2,20)",
    ] {
        show(&mut a, sql, &[]).await;
    }
    show(&mut b, "CREATE UNIQUE INDEX tk ON t(k)", &[]).await;
    show(&mut a, "SELECT id FROM t WHERE k=10", &[]).await;
    show(&mut a, "SELECT id FROM t WHERE k+0=10", &[]).await;
    a.commit().await?;
    for sql in [
        "SELECT id FROM t WHERE k=20",
        "SELECT id FROM t WHERE k+0=20",
        "INSERT INTO t VALUES(3,20)",
        "COMMIT",
        "SELECT id,k FROM t ORDER BY id",
    ] {
        show(&mut b, sql, &[]).await;
    }
    show(&mut b, "CREATE TABLE bigs(id INTEGER PRIMARY KEY)", &[]).await;
    show(&mut b, "INSERT INTO bigs VALUES(9007199254740993)", &[]).await;
    for sql in [
        "SELECT id FROM bigs WHERE id=$1",
        "SELECT id FROM bigs WHERE id+0=$1",
    ] {
        show(&mut b, sql, &[Value::Float64(9007199254740992.0)]).await;
    }
    for sql in [
        "CREATE TABLE nx(id INTEGER PRIMARY KEY, k NUMBER)",
        "CREATE INDEX ix ON nx(k)",
        "INSERT INTO nx VALUES(1,7)",
        "SELECT id FROM nx WHERE k=7",
        "SELECT id FROM nx WHERE k+0=7",
        "CREATE TABLE lft(k INTEGER PRIMARY KEY,x INTEGER)",
        "CREATE TABLE rgt(k INTEGER PRIMARY KEY,y INTEGER)",
        "INSERT INTO lft VALUES(1,10)",
        "INSERT INTO rgt VALUES(1,11)",
        "SELECT x,y FROM lft JOIN rgt USING(k)",
        "SELECT x,y FROM lft NATURAL JOIN rgt",
        "SELECT x,y FROM lft JOIN rgt ON lft.k=rgt.k",
        "CREATE TABLE z(id INTEGER PRIMARY KEY, v BINARY_DOUBLE)",
    ] {
        show(&mut b, sql, &[]).await;
    }
    for (id, v) in [(1, -0.0), (2, 0.0)] {
        show(
            &mut b,
            "INSERT INTO z VALUES($1,$2)",
            &[Value::Int64(id), Value::Float64(v)],
        )
        .await;
    }
    show(&mut b, "SELECT v,COUNT(*) FROM z GROUP BY v", &[]).await;
    show(&mut b, "SELECT COUNT(*) FROM z a JOIN z b ON a.v=b.v", &[]).await;
    b.commit().await?;
    show(&mut a, "SELECT x FROM lft", &[]).await;
    show(&mut b, "UPDATE lft SET x=42", &[]).await;
    b.commit().await?;
    show(&mut a, "SELECT x FROM lft", &[]).await;
    a.commit().await?;
    show(&mut a, "SELECT x FROM lft", &[]).await;
    Ok(())
}
#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let db = Database::in_memory()?;
    println!("Memory");
    check(&db).await?;
    let folder = tempfile::tempdir()?;
    println!("File");
    check(&Database::open(folder.path())?).await?;
    println!("Reopened");
    let file = Database::open(folder.path())?;
    let mut c = file.oracle_session();
    for sql in [
        "SELECT id FROM t WHERE k=20",
        "SELECT id FROM t WHERE k+0=20",
        "SELECT id FROM nums",
    ] {
        show(&mut c, sql, &[]).await;
    }
    // The listener authenticates against the catalog: provision the account
    // the client below logs in with.
    let mut owner = db.oracle_session();
    for sql in [
        "CREATE USER scott IDENTIFIED BY \"fixture-scott-pw\"",
        "GRANT DBA TO scott",
    ] {
        owner.execute(sql, &[]).await?;
    }
    let handle = db.serve_tns("127.0.0.1:0").await?;
    let conn = Connection::connect_with_config(Config::new(
        "127.0.0.1",
        handle.local_addr().port(),
        "TRIXDB",
        "scott",
        "fixture-scott-pw",
    ))
    .await?;
    for sql in ["SELECT 1 FROM DUAL", "/* trace */ SELECT 1 FROM DUAL"] {
        println!(
            "{sql} => {:?}",
            conn.query(sql, &[]).await.map(|r| r.rows.len())
        );
    }
    handle.stop().await;
    println!(
        "Query after stop => {:?}",
        conn.query("SELECT 2 FROM DUAL", &[])
            .await
            .map(|r| r.rows.len())
    );
    Ok(())
}

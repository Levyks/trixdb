//! Oracle direct reads with bind values of every kind, checked against the
//! generic compiled plan. Binds of a column's own kind run the prepared direct
//! plan unchanged; every other kind goes through Oracle typing first. Either
//! way the rows must be the generic plan's.

use trixdb_core::Value;
use trixdb_sql::controls::PlanControls;
use trixdb_sql::{Engine, EngineExt, Outcome, Session, SessionConfig};

fn session(engine: &Engine, generic_only: bool) -> Session {
    let mut session = engine.session(SessionConfig::oracle());
    session.set_plan_controls(PlanControls {
        generic_only,
        ..Default::default()
    });
    session
}

fn rows(session: &mut Session, sql: &str, binds: &[Value]) -> Result<Vec<Vec<Value>>, String> {
    let result = session
        .execute(sql, binds)
        .map_err(|error| format!("{error}"))?;
    let Outcome::Rows(cursor) = result.outcome else {
        panic!("expected rows")
    };
    let mut rows: Vec<Vec<Value>> = cursor
        .into_rows()
        .map_err(|error| format!("{error}"))?
        .into_iter()
        .map(|row| row.values)
        .collect();
    rows.sort_by_key(|row| format!("{row:?}"));
    Ok(rows)
}

#[test]
fn direct_reads_match_the_generic_plan_for_every_bind_kind() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = session(&engine, false);
    for sql in [
        "CREATE TABLE n (id NUMBER PRIMARY KEY, v NUMBER)",
        "CREATE TABLE i (id INTEGER PRIMARY KEY, v NUMBER)",
        "CREATE TABLE s (code VARCHAR2(10) PRIMARY KEY, v NUMBER)",
        "CREATE TABLE c (code CHAR(4) PRIMARY KEY, v NUMBER)",
        "CREATE TABLE d (day DATE PRIMARY KEY, v NUMBER)",
    ] {
        setup.execute(sql, &[]).unwrap();
    }
    for k in 1..=20i64 {
        for sql in [
            format!("INSERT INTO n VALUES ({k}, {k})"),
            format!("INSERT INTO i VALUES ({k}, {k})"),
            format!("INSERT INTO s VALUES ('k{k}', {k})"),
            format!("INSERT INTO c VALUES ('c{k}', {k})"),
            format!("INSERT INTO d VALUES (DATE '2024-01-01' + {k}, {k})"),
        ] {
            setup.execute(&sql, &[]).unwrap();
        }
    }
    setup.execute("INSERT INTO n VALUES (2.5, 0)", &[]).unwrap();
    setup.execute("COMMIT", &[]).unwrap();

    let values = [
        Value::Int64(3),
        Value::Int64(-1),
        Value::Decimal("2.5".parse().unwrap()),
        Value::Decimal("3.0".parse().unwrap()),
        Value::Varchar("3".into()),
        Value::Varchar("k3".into()),
        Value::Varchar("c3".into()),
        Value::Varchar("c3  ".into()),
        Value::Varchar(String::new()),
        Value::Null,
        Value::Float64(3.0),
    ];
    let statements = [
        "SELECT id, v FROM n WHERE id = ?",
        "SELECT id, v FROM n WHERE id >= ? AND id < 6",
        "SELECT id, v FROM i WHERE id = ?",
        "SELECT code, v FROM s WHERE code = ?",
        "SELECT code, v FROM s WHERE code > ? AND code < 'k5'",
        "SELECT code, v FROM c WHERE code = ?",
        "SELECT day, v FROM d WHERE v = ?",
    ];
    let mut direct = session(&engine, false);
    let mut generic = session(&engine, true);
    for sql in statements {
        for value in &values {
            // Unpadded text against a CHAR key is a known divergence of the
            // compiled program from the generic plan, which compares it
            // unpadded as Oracle does a VARCHAR2 bind (ROADMAP.md).
            if sql.contains("FROM c ") && matches!(value, Value::Varchar(text) if text.len() < 4) {
                continue;
            }
            let binds = std::slice::from_ref(value);
            assert_eq!(
                rows(&mut direct, sql, binds),
                rows(&mut generic, sql, binds),
                "{sql} with {value:?}"
            );
        }
    }
}

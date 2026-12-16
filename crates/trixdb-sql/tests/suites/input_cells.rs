//! Q2.1 input-cell semantics: omitted columns and the DEFAULT keyword receive
//! defaults; supplied NULL stays NULL even when a default exists.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

fn scalar(session: &mut trixdb_sql::Session, sql: &str) -> Value {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    rows.next_row().unwrap().unwrap().values[0].clone()
}

#[test]
fn default_matrix_omitted_keyword_supplied_null_zero_seven() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE dm(id INTEGER, v INTEGER DEFAULT 42)", &[])
        .unwrap();
    // omitted -> 42
    session
        .execute("INSERT INTO dm(id) VALUES (1)", &[])
        .unwrap();
    // DEFAULT keyword -> 42
    session
        .execute("INSERT INTO dm(id, v) VALUES (2, DEFAULT)", &[])
        .unwrap();
    // explicit NULL -> NULL (the pre-Q2.1 fill-everywhere bug would write 42)
    session
        .execute("INSERT INTO dm(id, v) VALUES (3, NULL)", &[])
        .unwrap();
    // NULL bind -> NULL
    session
        .execute("INSERT INTO dm(id, v) VALUES (4, ?)", &[Value::Null])
        .unwrap();
    // 0 and 7 pass through
    session
        .execute("INSERT INTO dm(id, v) VALUES (5, 0)", &[])
        .unwrap();
    session
        .execute("INSERT INTO dm(id, v) VALUES (6, 7)", &[])
        .unwrap();
    session.commit().unwrap();

    let expected = [
        (1, Value::Int64(42)),
        (2, Value::Int64(42)),
        (3, Value::Null),
        (4, Value::Null),
        (5, Value::Int64(0)),
        (6, Value::Int64(7)),
    ];
    for (id, want) in expected {
        let got = scalar(&mut session, &format!("SELECT v FROM dm WHERE id = {id}"));
        assert_eq!(got, want, "row id={id}");
    }
}

#[test]
fn not_null_rejects_supplied_null_even_with_default_semantics() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE nn(id INTEGER, v INTEGER NOT NULL)", &[])
        .unwrap();
    let supplied = session.execute("INSERT INTO nn VALUES (1, NULL)", &[]);
    assert!(supplied.is_err(), "supplied NULL must violate NOT NULL");
}

#[test]
fn insert_select_cells_are_all_supplied() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE isrc(id INTEGER, v INTEGER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO isrc VALUES (1, NULL)", &[])
        .unwrap();
    session
        .execute("CREATE TABLE idst(id INTEGER, v INTEGER DEFAULT 42)", &[])
        .unwrap();
    session
        .execute("INSERT INTO idst SELECT * FROM isrc", &[])
        .unwrap();
    session.commit().unwrap();
    // INSERT SELECT supplies the NULL explicitly: no default substitution.
    let got = scalar(&mut session, "SELECT v FROM idst WHERE id = 1");
    assert_eq!(got, Value::Null);
}

#[test]
fn multi_values_rows_share_no_default_state() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE mv(id INTEGER, v INTEGER DEFAULT 42)", &[])
        .unwrap();
    session
        .execute(
            "INSERT INTO mv(id, v) VALUES (1, DEFAULT), (2, NULL), (3, 9)",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    assert_eq!(
        scalar(&mut session, "SELECT v FROM mv WHERE id = 1"),
        Value::Int64(42)
    );
    assert_eq!(
        scalar(&mut session, "SELECT v FROM mv WHERE id = 2"),
        Value::Null
    );
    assert_eq!(
        scalar(&mut session, "SELECT v FROM mv WHERE id = 3"),
        Value::Int64(9)
    );
}

#[test]
fn default_semantics_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE ro(id INTEGER, v INTEGER DEFAULT 42)", &[])
            .unwrap();
        session.commit().unwrap();
    }
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("INSERT INTO ro(id, v) VALUES (1, NULL)", &[])
        .unwrap();
    session
        .execute("INSERT INTO ro(id) VALUES (2)", &[])
        .unwrap();
    session.commit().unwrap();
    assert_eq!(
        scalar(&mut session, "SELECT v FROM ro WHERE id = 1"),
        Value::Null
    );
    assert_eq!(
        scalar(&mut session, "SELECT v FROM ro WHERE id = 2"),
        Value::Int64(42)
    );
}

#[test]
fn default_on_null_replaces_a_supplied_null() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE don(id INTEGER PRIMARY KEY, v INTEGER DEFAULT ON NULL 42)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO don VALUES (1, NULL)", &[])
        .unwrap();
    session
        .execute("INSERT INTO don VALUES (2, 7)", &[])
        .unwrap();
    session
        .execute("INSERT INTO don(id) VALUES (3)", &[])
        .unwrap();
    assert_eq!(
        scalar(&mut session, "SELECT v FROM don WHERE id = 1"),
        Value::Int64(42)
    );
    assert_eq!(
        scalar(&mut session, "SELECT v FROM don WHERE id = 2"),
        Value::Int64(7)
    );
    assert_eq!(
        scalar(&mut session, "SELECT v FROM don WHERE id = 3"),
        Value::Int64(42)
    );
}


use trixdb_sql::EngineExt as _;

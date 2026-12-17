//! Trigger index/body compilation cache and failure scoping regressions.

#[allow(unused_imports)]
use trixdb_engine::trigger::stats;

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
use trixdb_sql::{Engine, SessionConfig};

fn exec(session: &mut trixdb_sql::Session, sql: &str) -> Result<(), trixdb_core::DbError> {
    session.execute(sql, &[]).map(|_| ())
}

#[test]
fn trigger_index_and_bodies_compile_once_per_definition_and_survive_reopen() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    stats::reset();
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("db");
    {
        let engine = Engine::open(&dir).unwrap();
        let mut oracle = engine.session(SessionConfig::oracle());
        exec(&mut oracle, "CREATE TABLE a (id NUMBER PRIMARY KEY)").unwrap();
        exec(&mut oracle, "CREATE TABLE alog (id NUMBER PRIMARY KEY)").unwrap();
        exec(&mut oracle, "CREATE TABLE b (id NUMBER PRIMARY KEY)").unwrap();
        exec(&mut oracle, "CREATE TABLE blog (id NUMBER PRIMARY KEY)").unwrap();
        exec(
            &mut oracle,
            "CREATE TRIGGER trg_a AFTER INSERT ON a FOR EACH ROW \
             BEGIN INSERT INTO alog VALUES (:NEW.id); END;",
        )
        .unwrap();
        exec(
            &mut oracle,
            "CREATE TRIGGER trg_b AFTER INSERT ON b FOR EACH ROW \
             BEGIN INSERT INTO blog VALUES (:NEW.id); END;",
        )
        .unwrap();
        oracle.commit().unwrap();
        let created = stats::snapshot();
        assert!(
            created.header_compiles >= 1,
            "CREATE-time definition maintenance compiles headers: {created:?}"
        );
        assert_eq!(created.body_compiles, 0, "bodies stay lazy: {created:?}");

        stats::reset();
        exec(&mut oracle, "INSERT INTO a VALUES (1)").unwrap();
        let after_first = stats::snapshot();
        assert_eq!(after_first.index_builds, 1, "{after_first:?}");
        assert!(after_first.header_compiles <= 2, "{after_first:?}");
        assert_eq!(after_first.body_compiles, 1, "{after_first:?}");
        exec(&mut oracle, "INSERT INTO a VALUES (2)").unwrap();
        let after_second = stats::snapshot();
        assert_eq!(after_second.index_builds, after_first.index_builds);
        assert_eq!(after_second.header_compiles, after_first.header_compiles);
        assert_eq!(after_second.body_compiles, after_first.body_compiles);
        exec(&mut oracle, "INSERT INTO b VALUES (1)").unwrap();
        let after_b = stats::snapshot();
        assert_eq!(after_b.index_builds, 1, "unrelated trigger avoided rescan");
        assert_eq!(after_b.header_compiles, after_first.header_compiles);
        assert_eq!(after_b.body_compiles, 2, "only b body compiled");
        oracle.commit().unwrap();
    }
    {
        let engine = Engine::open(&dir).unwrap();
        let mut oracle = engine.session(SessionConfig::oracle());
        stats::reset();
        exec(&mut oracle, "INSERT INTO a VALUES (3)").unwrap();
        let reopened = stats::snapshot();
        assert_eq!(reopened.index_builds, 1, "{reopened:?}");
        assert_eq!(reopened.header_compiles, 2, "{reopened:?}");
        assert_eq!(
            reopened.body_compiles, 1,
            "lazy body recompile after reopen"
        );
        exec(&mut oracle, "INSERT INTO a VALUES (4)").unwrap();
        let cached = stats::snapshot();
        assert_eq!(cached.body_compiles, 1);
        assert_eq!(cached.header_compiles, 2);
        assert_eq!(cached.index_builds, 1);
    }
}

#[test]
fn invalid_trigger_body_is_scoped_to_its_own_table() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    stats::reset();
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    exec(&mut oracle, "CREATE TABLE good (id NUMBER PRIMARY KEY)").unwrap();
    exec(&mut oracle, "CREATE TABLE bad (id NUMBER PRIMARY KEY)").unwrap();
    exec(
        &mut oracle,
        "CREATE TRIGGER good_trg AFTER INSERT ON good FOR EACH ROW BEGIN NULL; END;",
    )
    .unwrap();
    exec(
        &mut oracle,
        "CREATE TRIGGER bad_trg AFTER INSERT ON bad FOR EACH ROW BEGIN SELECT FROM; END;",
    )
    .unwrap();
    oracle.commit().unwrap();
    stats::reset();
    exec(&mut oracle, "INSERT INTO good VALUES (1)").unwrap();
    let good = stats::snapshot();
    assert_eq!(good.index_builds, 1, "header index built for the cut");
    assert!(good.header_compiles <= 2, "{good:?}");
    assert_eq!(good.body_compiles, 1, "bad body not compiled by good write");
    let error = exec(&mut oracle, "INSERT INTO bad VALUES (1)").unwrap_err();
    assert!(!error.to_string().is_empty());
    // The failure stays scoped; another table continues to work.
    exec(&mut oracle, "INSERT INTO good VALUES (2)").unwrap();
    let after_bad = stats::snapshot();
    assert_eq!(after_bad.index_builds, 1);
    assert_eq!(after_bad.header_compiles, good.header_compiles);
    assert_eq!(after_bad.body_compiles, good.body_compiles + 1);
    let rows = oracle
        .query("SELECT COUNT(*) FROM good", &[])
        .unwrap()
        .into_rows()
        .unwrap();
    assert_eq!(rows[0].values[0], trixdb_core::Value::Int64(2));
}

use trixdb_sql::EngineExt as _;

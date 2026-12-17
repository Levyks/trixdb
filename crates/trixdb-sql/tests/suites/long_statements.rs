//! Statements of thousands of terms, as applications generate them. None may
//! exhaust the stack: they run, or are refused with an error.

use trixdb_core::DbError;
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

/// Unoptimized builds use many times the stack of a release.
fn with_room(test: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(test)
        .unwrap()
        .join()
        .unwrap();
}

fn count(session: &mut Session, sql: &str) -> Result<usize, DbError> {
    match session.execute(sql, &[])?.outcome {
        Outcome::Rows(cursor) => cursor.into_rows().map(|rows| rows.len()),
        _ => Ok(0),
    }
}

#[test]
fn chains_of_thousands_of_terms_run() {
    with_room(|| {
        for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
            let engine = Engine::in_memory().unwrap();
            let mut s = engine.session(config);
            s.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[])
                .unwrap();
            s.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
            s.execute("INSERT INTO t VALUES (2999)", &[]).unwrap();
            let terms = |link: &str| (1..3000).map(|n| format!("{link}{n}")).collect::<String>();
            let any = format!("SELECT id FROM t WHERE id = 0{}", terms(" OR id = "));
            assert_eq!(count(&mut s, &any).unwrap(), 2);
            let none = format!("SELECT id FROM t WHERE id > 0{}", terms(" AND id <> "));
            assert_eq!(count(&mut s, &none).unwrap(), 0);
            let all = format!(
                "SELECT id FROM t{}",
                " UNION ALL SELECT id FROM t".repeat(3000)
            );
            assert_eq!(count(&mut s, &all).unwrap(), 6002);
            let distinct = format!("SELECT id FROM t{}", " UNION SELECT id FROM t".repeat(3000));
            assert_eq!(count(&mut s, &distinct).unwrap(), 2);
            let update = format!("UPDATE t SET id = id WHERE id = 0{}", terms(" OR id = "));
            s.execute(&update, &[]).unwrap();
        }
    });
}

/// The first error of `OR` and the branches of `UNION ALL` follow the order of
/// the text, also in a chain long enough to be balanced.
#[test]
fn a_long_chain_keeps_the_order_of_its_terms() {
    with_room(|| {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(SessionConfig::oracle());
        let union: String = (1..100)
            .map(|n| format!(" UNION ALL SELECT {n} FROM dual"))
            .collect();
        let Outcome::Rows(cursor) = s
            .execute(&format!("SELECT 0 FROM dual{union}"), &[])
            .unwrap()
            .outcome
        else {
            panic!("rows expected");
        };
        let found: Vec<_> = cursor
            .into_rows()
            .unwrap()
            .iter()
            .map(|row| row.values[0].as_i64_lossless().unwrap())
            .collect();
        assert_eq!(found, (0..100).collect::<Vec<_>>());
        // A true term hides the division by zero after it and not one before,
        // in a chain of any length.
        s.execute("CREATE TABLE t (id NUMBER PRIMARY KEY)", &[])
            .unwrap();
        s.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
        for length in [0, 50] {
            let no = " OR id = 7".repeat(length);
            let (yes, fails) = ("id = 1", "1 / (id - 1) = 1");
            let hidden = format!("SELECT id FROM t WHERE id = 9{no} OR {yes} OR {fails}{no}");
            assert_eq!(count(&mut s, &hidden).unwrap(), 1, "{length}");
            let reached = format!("SELECT id FROM t WHERE id = 9{no} OR {fails} OR {yes}{no}");
            assert!(count(&mut s, &reached).is_err(), "{length}");
        }
    });
}

#[test]
fn a_statement_too_deep_to_run_is_refused() {
    with_room(|| {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(SessionConfig::oracle());
        s.execute("CREATE TABLE t (id NUMBER PRIMARY KEY)", &[])
            .unwrap();
        for terms in [1_000, 100_000] {
            for sql in [
                format!("SELECT id{} FROM t", " + 1".repeat(terms)),
                format!("SELECT 'a'{} FROM dual", " || 'b'".repeat(terms)),
                format!(
                    "SELECT id FROM t{}",
                    " MINUS SELECT id FROM t".repeat(terms)
                ),
                format!(
                    "ALTER TABLE t ADD n NUMBER DEFAULT 1{}",
                    " + 1".repeat(terms)
                ),
                format!(
                    "INSERT ALL INTO t VALUES (1{}) SELECT 1 FROM dual",
                    " + 1".repeat(terms)
                ),
                format!(
                    "DECLARE v NUMBER; BEGIN v := 1{}; END;",
                    " + 1".repeat(terms)
                ),
                format!("DECLARE v NUMBER; BEGIN v := {}1; END;", "- ".repeat(terms)),
                format!(
                    "DECLARE v NUMBER; BEGIN v := {}1{}; END;",
                    "(".repeat(terms),
                    ")".repeat(terms)
                ),
                format!(
                    "BEGIN {} NULL; {} END;",
                    "IF 1 = 1 THEN ".repeat(terms),
                    "END IF; ".repeat(terms)
                ),
            ] {
                let error = count(&mut s, &sql).unwrap_err();
                assert!(
                    matches!(error, DbError::ResourceExceeded(_)),
                    "{}: {error:?}",
                    &sql[..60]
                );
            }
        }
        // The session goes on.
        assert_eq!(count(&mut s, "SELECT 1 FROM dual").unwrap(), 1);
    });
}

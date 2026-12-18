//! Statements one Oracle release accepts and the other refuses, with the
//! answers 11.2.0.2 and 23.26 gave, run in order on one schema.

use trixdb_core::Release;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, Outcome, SessionConfig};

const RECORDED: &str = include_str!("../fixtures/oracle_releases.txt");

/// Statements this engine is known to answer differently, each after the
/// release it is open for. One that starts to match fails the test, so the
/// list says what is missing.
const OPEN: &str = include_str!("../fixtures/oracle_releases_open.txt");

fn differing(release: Release, label: &str) -> Vec<String> {
    let known: Vec<&str> = OPEN
        .lines()
        .filter_map(|line| line.strip_prefix(label)?.strip_prefix(' '))
        .collect();
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig {
        release,
        ..SessionConfig::oracle()
    });
    let mut wrong = Vec::new();
    for line in RECORDED.lines().filter(|line| !line.starts_with('#')) {
        let (sql, answers) = line.split_once(" ==> ").unwrap();
        let (eleven, current) = answers.split_once(" | ").unwrap();
        let wanted = match release {
            Release::Oracle11 => eleven,
            Release::Current => current,
        };
        let got = match session.execute(sql, &[]).map(|done| done.outcome) {
            Ok(Outcome::Rows(rows)) => rows.into_rows().map(|_| ()),
            Ok(_) => Ok(()),
            Err(error) => Err(error),
        };
        let shown = match &got {
            Ok(()) => "ok".to_string(),
            Err(error) => format!("{:05}", trixdb_sql::oracle::code(error)),
        };
        match (shown == wanted, known.contains(&sql)) {
            (true, true) => wrong.push(format!("{sql}\n    matches now; take it off the list")),
            (false, false) => wrong.push(format!(
                "{sql}\n    want {wanted}\n    got  {shown} {}",
                got.err().map(|error| error.to_string()).unwrap_or_default()
            )),
            _ => {}
        }
    }
    wrong
}

#[test]
fn eleven_refuses_what_it_does_not_have() {
    let wrong = differing(Release::Oracle11, "11");
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn the_current_release_answers_as_recorded() {
    let wrong = differing(Release::Current, "23");
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// Scalar subqueries in a select list compare in their WHERE on 11g as on
/// 23 (the corpus cases `correlated_scalar_projection` and
/// `subquery_correlated_to_group` against both references); only a
/// comparison grouped as a value is refused.
#[test]
fn eleven_accepts_scalar_subqueries_that_compare() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig {
        release: Release::Oracle11,
        ..SessionConfig::oracle()
    });
    for sql in [
        "SELECT (SELECT 1 FROM DUAL WHERE 1 = 1) FROM DUAL",
        "SELECT 2, (SELECT d.dummy FROM DUAL d WHERE d.dummy = 'X') FROM DUAL",
        "SELECT (SELECT (SELECT 3 FROM DUAL WHERE 2 > 1) FROM DUAL) FROM DUAL",
    ] {
        let outcome = session.execute(sql, &[]).map(|done| done.outcome);
        assert!(
            matches!(outcome, Ok(Outcome::Rows(_))),
            "{sql}: {:?}",
            outcome.err()
        );
    }
    let grouped = session.execute("SELECT (1 = 1) FROM DUAL", &[]);
    assert!(grouped.is_err(), "a grouped comparison stays refused");
}

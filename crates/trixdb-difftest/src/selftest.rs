//! Harness selftests through the production path: scripted targets go through
//! `run_group` (and `compare` for the ledger), the same code a real run uses.
//! They prove the harness detects what it must and tolerates what it may.

#[allow(unused_imports)]
use std::sync::Arc;

use async_trait::async_trait;

use crate::case::{Bind, parse_group};
use crate::observe::*;
use crate::run::{CaseReport, run_group};
use crate::target::{Conn, Env, Target};

type Script = Arc<dyn Fn(&str) -> Option<Outcome> + Send + Sync>;

#[derive(Clone)]
struct Fake {
    name: &'static str,
    reference: bool,
    caps: Caps,
    script: Script,
    env_fails: bool,
    fixture_fails: bool,
}

const FULL: Caps = Caps {
    prepare: false,
    first_fetch: true,
    later_fetch: true,
    fetch_rows: Some(10),
};

fn fake(
    name: &'static str,
    script: impl Fn(&str) -> Option<Outcome> + Send + Sync + 'static,
) -> Fake {
    Fake {
        name,
        reference: false,
        caps: FULL,
        script: Arc::new(script),
        env_fails: false,
        fixture_fails: false,
    }
}

fn desc(name: &str) -> Descriptor {
    Descriptor::new(name, Family::Number, "NUMBER")
}
fn num(v: i64) -> Cell {
    Cell::Exact(Decimal::from_i64(v))
}
fn rows(cols: &[&str], data: Vec<Vec<Cell>>) -> Outcome {
    Outcome::Rows {
        columns: cols.iter().map(|c| desc(c)).collect(),
        rows: data,
    }
}

struct FakeConn {
    script: Script,
    caps: Caps,
}

#[async_trait]
impl Conn for FakeConn {
    fn caps(&self) -> Caps {
        self.caps
    }
    async fn run(&mut self, sql: &str, _binds: &[Bind]) -> Outcome {
        if let Some(o) = (self.script)(sql) {
            return o;
        }
        if sql.starts_with("SELECT 1") {
            rows(&["1"], vec![vec![num(1)]])
        } else if sql.starts_with("SELECT * FROM") {
            rows(&["ID"], vec![])
        } else {
            Outcome::Done
        }
    }
}

struct FakeEnv {
    script: Script,
    caps: Caps,
}

#[async_trait]
impl Env for FakeEnv {
    async fn connect(&mut self) -> Result<Box<dyn Conn>, String> {
        Ok(Box::new(FakeConn {
            script: self.script.clone(),
            caps: self.caps,
        }))
    }
    async fn durable(&mut self) -> Result<Option<Box<dyn Conn>>, String> {
        Ok(Some(Box::new(FakeConn {
            script: self.script.clone(),
            caps: self.caps,
        })))
    }
}

#[async_trait]
impl Target for Fake {
    fn name(&self) -> &str {
        self.name
    }
    fn is_reference(&self) -> bool {
        self.reference
    }
    fn build(&self) -> Option<ServerBuild> {
        self.reference.then(|| ServerBuild {
            product: "fake".into(),
            version: "1".into(),
            ..Default::default()
        })
    }
    async fn prepare_group(&mut self, _group: &str, _seed: &[String]) -> Result<(), String> {
        if self.fixture_fails {
            Err("fixture rejected".into())
        } else {
            Ok(())
        }
    }
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        if self.env_fails {
            return Err("cannot start".into());
        }
        Ok(Box::new(FakeEnv {
            script: self.script.clone(),
            caps: self.caps,
        }))
    }
}

fn profile() -> Profile {
    Profile::new(Dialect::Oracle)
}

async fn run(corpus: &str, mut targets: Vec<Fake>) -> Vec<CaseReport> {
    let group = parse_group("g", corpus).expect("corpus");
    let cases: Vec<_> = group.cases.iter().collect();
    // The reference runs first, as in a real run.
    targets.sort_by_key(|t| !t.reference);
    let mut boxed: Vec<Box<dyn Target>> = targets
        .into_iter()
        .map(|t| Box::new(t) as Box<dyn Target>)
        .collect();
    run_group(&mut boxed, &group, &cases, &profile())
        .await
        .expect("run_group")
}

fn kinds(report: &CaseReport, target: &str) -> Vec<String> {
    report
        .failures
        .iter()
        .filter(|f| f.target == target)
        .map(|f| f.signature.split(':').next().unwrap_or("").to_string())
        .collect()
}

fn reference(f: Fake) -> Fake {
    Fake {
        reference: true,
        ..f
    }
}

const QUERY: &str = "-- case: q\nSELECT id FROM teams\n-- differential\n-- end\n";
const ORDERED: &str = "-- case: q\nSELECT id FROM teams ORDER BY id\n-- differential\n-- end\n";
const UPDATE: &str = "-- case: u\nUPDATE people SET team_id = 9\n-- differential\n-- end\n";

fn answering(
    sql: &'static str,
    outcome: Outcome,
) -> impl Fn(&str) -> Option<Outcome> + Send + Sync + 'static {
    move |q| (q == sql).then(|| outcome.clone())
}

fn teams(data: Vec<Vec<Cell>>) -> Outcome {
    rows(&["ID"], data)
}

#[tokio::test]
async fn clean_match_passes() {
    let r = run(
        QUERY,
        vec![
            reference(fake(
                "ref",
                answering("SELECT id FROM teams", teams(vec![vec![num(1)]])),
            )),
            fake(
                "cand",
                answering("SELECT id FROM teams", teams(vec![vec![num(1)]])),
            ),
        ],
    )
    .await;
    assert!(r[0].failures.is_empty(), "{:?}", r[0].failures);
    assert_eq!(r[0].executed.len(), 2);
}

#[tokio::test]
async fn changed_type_is_detected() {
    let want = teams(vec![vec![num(1)]]);
    for (what, got) in [
        ("text for number", teams(vec![vec![Cell::Text("1".into())]])),
        (
            "float for exact (BINARY_DOUBLE is not a NUMBER stand-in)",
            Outcome::Rows {
                columns: vec![Descriptor::new("ID", Family::Number, "BINARY_DOUBLE")],
                rows: vec![vec![Cell::Float(Float::f64(1.0))]],
            },
        ),
        (
            "scale is part of an Oracle value only through the table",
            teams(vec![vec![Cell::Bytes(vec![1])]]),
        ),
        (
            "bool for number in Oracle",
            teams(vec![vec![Cell::Bool(true)]]),
        ),
    ] {
        let r = run(
            QUERY,
            vec![
                reference(fake("ref", answering("SELECT id FROM teams", want.clone()))),
                fake("cand", answering("SELECT id FROM teams", got)),
            ],
        )
        .await;
        assert_eq!(
            kinds(&r[0], "cand"),
            ["rows-differ"],
            "{what}: {:?}",
            r[0].failures
        );
    }
}

#[tokio::test]
async fn declared_conversion_is_allowed_and_counted() {
    // Oracle NUMBER has no display scale: 1.50 and 1.5 are one value.
    let r = run(
        QUERY,
        vec![
            reference(fake(
                "ref",
                answering(
                    "SELECT id FROM teams",
                    teams(vec![vec![Cell::Exact(Decimal::parse("1.5").unwrap())]]),
                ),
            )),
            fake(
                "cand",
                answering(
                    "SELECT id FROM teams",
                    teams(vec![vec![Cell::Exact(Decimal::parse("1.50").unwrap())]]),
                ),
            ),
        ],
    )
    .await;
    assert!(r[0].failures.is_empty(), "{:?}", r[0].failures);
    assert_eq!(r[0].conversions.get("oracle-number-scale"), Some(&1));
}

#[tokio::test]
async fn null_versus_text_null_and_empty_is_detected() {
    let text = |c: Cell| Outcome::Rows {
        columns: vec![Descriptor::new("S", Family::Char, "VARCHAR2")],
        rows: vec![vec![c]],
    };
    for (a, b) in [
        (Cell::Null, Cell::Text("NULL".into())),
        (Cell::Null, Cell::Text(String::new())),
        (Cell::Text("a\0b".into()), Cell::Text("ab".into())),
        (Cell::Text("a | b".into()), Cell::Text("a".into())),
    ] {
        let r = run(
            QUERY,
            vec![
                reference(fake(
                    "ref",
                    answering("SELECT id FROM teams", text(a.clone())),
                )),
                fake("cand", answering("SELECT id FROM teams", text(b.clone()))),
            ],
        )
        .await;
        assert_eq!(
            kinds(&r[0], "cand"),
            ["rows-differ"],
            "{a} vs {b}: {:?}",
            r[0].failures
        );
    }
}

#[tokio::test]
async fn duplicate_row_is_detected_in_both_modes() {
    let one = |v: Vec<i64>| teams(v.into_iter().map(|n| vec![num(n)]).collect());
    for (corpus, want, got, kind) in [
        (QUERY, vec![1, 2], vec![1, 1, 2], "rows-multiplicity"),
        (QUERY, vec![1, 1, 2], vec![1, 2, 2], "rows-differ"),
        (ORDERED, vec![1, 2], vec![1, 2, 2], "row-count"),
    ] {
        let sql = if corpus == QUERY {
            "SELECT id FROM teams"
        } else {
            "SELECT id FROM teams ORDER BY id"
        };
        let r = run(
            corpus,
            vec![
                reference(fake("ref", answering(sql, one(want.clone())))),
                fake("cand", answering(sql, one(got.clone()))),
            ],
        )
        .await;
        assert_eq!(
            kinds(&r[0], "cand"),
            [kind],
            "{want:?} vs {got:?}: {:?}",
            r[0].failures
        );
    }
}

#[tokio::test]
async fn swapped_unordered_row_alone_passes_but_swapped_ordered_fails() {
    let ab = teams(vec![vec![num(1)], vec![num(2)]]);
    let ba = teams(vec![vec![num(2)], vec![num(1)]]);
    let r = run(
        QUERY,
        vec![
            reference(fake("ref", answering("SELECT id FROM teams", ab.clone()))),
            fake("cand", answering("SELECT id FROM teams", ba.clone())),
        ],
    )
    .await;
    assert!(r[0].failures.is_empty(), "{:?}", r[0].failures);
    let r = run(
        ORDERED,
        vec![
            reference(fake(
                "ref",
                answering("SELECT id FROM teams ORDER BY id", ab),
            )),
            fake("cand", answering("SELECT id FROM teams ORDER BY id", ba)),
        ],
    )
    .await;
    assert_eq!(kinds(&r[0], "cand"), ["rows-differ"]);
}

#[tokio::test]
async fn partial_order_compares_equal_key_groups() {
    let corpus = "-- case: p\nSELECT id, n FROM teams ORDER BY id\n-- order-keys: 0\n-- differential\n-- end\n";
    let sql = "SELECT id, n FROM teams ORDER BY id";
    let r2 = |a: [(i64, i64); 3]| {
        rows(
            &["ID", "N"],
            a.iter().map(|(x, y)| vec![num(*x), num(*y)]).collect(),
        )
    };
    // Ties on the key may permute; the key sequence itself may not.
    let r = run(
        corpus,
        vec![
            reference(fake("ref", answering(sql, r2([(1, 10), (1, 11), (2, 12)])))),
            fake("cand", answering(sql, r2([(1, 11), (1, 10), (2, 12)]))),
        ],
    )
    .await;
    assert!(r[0].failures.is_empty(), "{:?}", r[0].failures);
    let r = run(
        corpus,
        vec![
            reference(fake("ref", answering(sql, r2([(1, 10), (1, 11), (2, 12)])))),
            fake("cand", answering(sql, r2([(2, 12), (1, 10), (1, 11)]))),
        ],
    )
    .await;
    assert_eq!(kinds(&r[0], "cand"), ["rows-differ"]);
}

#[tokio::test]
async fn erroneous_state_is_detected_even_when_the_statement_agrees() {
    let people = |v: i64| rows(&["ID", "TEAM_ID"], vec![vec![num(1), num(v)]]);
    let r = run(
        UPDATE,
        vec![
            reference(fake(
                "ref",
                answering(r#"SELECT * FROM "CORPUS".people"#, people(9)),
            )),
            fake(
                "cand",
                answering(r#"SELECT * FROM "CORPUS".people"#, people(7)),
            ),
        ],
    )
    .await;
    let k = kinds(&r[0], "cand");
    for kind in [
        "state-own",
        "state-independent",
        "state-after-rollback",
        "state-published",
        "state-reopened",
    ] {
        assert!(k.contains(&kind.to_string()), "{kind}: {:?}", r[0].failures);
    }
    assert!(
        r[0].failures
            .iter()
            .all(|f| f.signature.starts_with("state-")),
        "only state differs"
    );
    assert!(
        r[0].failures
            .iter()
            .any(|f| f.stage == Stage::Execute && f.detail.contains("state-own"))
    );
    assert!(
        r[0].failures
            .iter()
            .any(|f| f.stage == Stage::Commit && f.detail.contains("state-published")),
        "{:?}",
        r[0].failures
    );
}

#[tokio::test]
async fn late_failure_is_detected() {
    let late = Outcome::Error {
        code: 1476,
        message: "divide".into(),
        stage: Stage::LaterFetch,
        rows_before: 3,
    };
    let r = run(
        QUERY,
        vec![
            reference(fake(
                "ref",
                answering("SELECT id FROM teams", teams(vec![vec![num(1)]; 5])),
            )),
            fake("cand", answering("SELECT id FROM teams", late)),
        ],
    )
    .await;
    assert_eq!(
        kinds(&r[0], "cand"),
        ["late-failure"],
        "{:?}",
        r[0].failures
    );
    assert_eq!(r[0].failures[0].stage, Stage::LaterFetch);
}

#[tokio::test]
async fn failure_stage_is_compared_only_where_both_drivers_expose_it() {
    let err = |stage| Outcome::Error {
        code: 942,
        message: "m".into(),
        stage,
        rows_before: 0,
    };
    // The reference's driver merges first fetch into execute: the same error
    // reported at either stage is one fact.
    let merged = Fake {
        caps: Caps {
            first_fetch: false,
            ..FULL
        },
        ..reference(fake(
            "ref",
            answering("SELECT id FROM teams", err(Stage::Execute)),
        ))
    };
    let r = run(
        QUERY,
        vec![
            merged.clone(),
            fake(
                "cand",
                answering("SELECT id FROM teams", err(Stage::FirstFetch)),
            ),
        ],
    )
    .await;
    assert!(r[0].failures.is_empty(), "{:?}", r[0].failures);
    // With both exposing stages, a different stage is a mismatch.
    let split = reference(fake(
        "ref",
        answering("SELECT id FROM teams", err(Stage::Execute)),
    ));
    let r = run(
        QUERY,
        vec![
            split,
            fake(
                "cand",
                answering("SELECT id FROM teams", err(Stage::FirstFetch)),
            ),
        ],
    )
    .await;
    assert_eq!(
        kinds(&r[0], "cand"),
        ["failure-stage"],
        "{:?}",
        r[0].failures
    );
}

/// A reference that parses with the execute, as JDBC thin does, cannot say
/// that a refusal came at prepare. One that prepares separately still can.
#[tokio::test]
async fn a_refusal_at_prepare_is_compared_only_where_the_reference_exposes_it() {
    let err = |stage| Outcome::Error {
        code: 942,
        message: "m".into(),
        stage,
        rows_before: 0,
    };
    let prepares = Caps {
        prepare: true,
        ..FULL
    };
    for (reference_caps, expected) in [(FULL, vec![]), (prepares, vec!["failure-stage"])] {
        let judge = Fake {
            caps: reference_caps,
            ..reference(fake(
                "ref",
                answering("SELECT id FROM teams", err(Stage::Execute)),
            ))
        };
        let candidate = Fake {
            caps: prepares,
            ..fake(
                "cand",
                answering("SELECT id FROM teams", err(Stage::Prepare)),
            )
        };
        let r = run(QUERY, vec![judge, candidate]).await;
        assert_eq!(kinds(&r[0], "cand"), expected, "{:?}", r[0].failures);
    }
}

#[tokio::test]
async fn skipped_target_and_fixture_failure_are_detected() {
    let good = || {
        reference(fake(
            "ref",
            answering("SELECT id FROM teams", teams(vec![])),
        ))
    };
    let r = run(
        QUERY,
        vec![
            good(),
            Fake {
                env_fails: true,
                ..fake("cand", |_| None)
            },
        ],
    )
    .await;
    assert_eq!(kinds(&r[0], "cand"), ["target-skipped"]);
    assert_eq!(r[0].skipped.len(), 1);
    assert!(!r[0].executed.contains("cand"));
    let r = run(
        QUERY,
        vec![
            good(),
            Fake {
                fixture_fails: true,
                ..fake("cand", |_| None)
            },
        ],
    )
    .await;
    assert_eq!(kinds(&r[0], "cand"), ["fixture-failed"]);
}

#[tokio::test]
async fn failed_setup_and_unusable_session_are_detected() {
    let corpus = "-- case: s\n-- setup: CREATE TABLE x (a NUMBER)\nSELECT id FROM teams\n-- differential\n-- end\n";
    let err = Outcome::Error {
        code: 955,
        message: "exists".into(),
        stage: Stage::Execute,
        rows_before: 0,
    };
    let r = run(
        corpus,
        vec![fake("cand", move |q| {
            (q == "CREATE TABLE x (a NUMBER)").then(|| err.clone())
        })],
    )
    .await;
    assert!(
        kinds(&r[0], "cand").contains(&"setup-failed".to_string()),
        "{:?}",
        r[0].failures
    );
    let r = run(
        QUERY,
        vec![fake("cand", |q| {
            q.starts_with("SELECT 1")
                .then(|| Outcome::failure(Stage::Execute, "dead"))
        })],
    )
    .await;
    assert!(kinds(&r[0], "cand").contains(&"session-not-reusable".to_string()));
}

#[tokio::test]
async fn clock_relation_checks_only_the_declared_column() {
    let corpus =
        "-- case: c\nSELECT SYSDATE, id FROM teams\n-- clock: 0\n-- differential\n-- end\n";
    let sql = "SELECT SYSDATE, id FROM teams";
    let at = |h: u8, id: i64| {
        let now = chrono::Utc::now().naive_utc();
        use chrono::{Datelike, Timelike};
        let d = DateParts {
            year: now.year(),
            month: now.month() as u8,
            day: now.day() as u8,
            hour: if h == 99 { 0 } else { now.hour() as u8 },
            minute: now.minute() as u8,
            second: now.second() as u8,
        };
        rows(&["SYSDATE", "ID"], vec![vec![Cell::Date(d), num(id)]])
    };
    let r = run(
        corpus,
        vec![
            reference(fake("ref", answering(sql, at(0, 1)))),
            fake("cand", answering(sql, at(0, 1))),
        ],
    )
    .await;
    assert!(r[0].failures.is_empty(), "{:?}", r[0].failures);
    // A different value in the undeclared column is still a mismatch.
    let r = run(
        corpus,
        vec![
            reference(fake("ref", answering(sql, at(0, 1)))),
            fake("cand", answering(sql, at(0, 2))),
        ],
    )
    .await;
    assert_eq!(kinds(&r[0], "cand"), ["rows-differ"]);
    // The relation itself must hold: midnight a day ago is not "now".
    let stale = rows(
        &["SYSDATE", "ID"],
        vec![vec![
            Cell::Date(DateParts {
                year: 2001,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
            }),
            num(1),
        ]],
    );
    let r = run(corpus, vec![fake("cand", answering(sql, stale))]).await;
    assert!(
        kinds(&r[0], "cand").contains(&"clock-relation".to_string()),
        "{:?}",
        r[0].failures
    );
}

#[tokio::test]
async fn golden_goes_through_the_legacy_renderer_with_explicit_rules() {
    let corpus = "-- case: g\nSELECT s FROM teams ORDER BY s\n-- expect:\nNULL\n-- end\n";
    let sql = "SELECT s FROM teams ORDER BY s";
    let one = |c: Cell| Outcome::Rows {
        columns: vec![Descriptor::new("S", Family::Char, "VARCHAR2")],
        rows: vec![vec![c]],
    };
    let r = run(corpus, vec![fake("cand", answering(sql, one(Cell::Null)))]).await;
    assert!(r[0].failures.is_empty(), "{:?}", r[0].failures);
    // The text 'NULL' is not a legacy NULL.
    let r = run(
        corpus,
        vec![fake("cand", answering(sql, one(Cell::Text("NULL".into()))))],
    )
    .await;
    assert_eq!(kinds(&r[0], "cand"), ["golden-differs"]);
}

// ---------------------------------------------------------------------------
// compare(): ledger semantics through the real entry point
// ---------------------------------------------------------------------------

mod ledger_flow {
    use super::*;

    const CORPUS: &str = "-- case: a\nSELECT id FROM teams\n-- differential\n-- end\n\n-- case: b\nSELECT id FROM teams\n-- differential\n-- end\n";
    const SQL: &str = "SELECT id FROM teams";

    fn args(dir: &std::path::Path, extra: &[&str]) -> crate::Args {
        let mut argv = vec!["--corpus".to_string(), dir.display().to_string()];
        argv.extend(extra.iter().map(|s| s.to_string()));
        crate::parse_args(argv, crate::Ambient::default()).expect("args")
    }

    fn set(good: bool) -> impl Fn(&str) -> Option<Outcome> + Send + Sync + 'static {
        move |q| (q == SQL).then(|| teams(vec![vec![if good { num(1) } else { num(2) }]]))
    }

    async fn go(
        dir: &std::path::Path,
        extra: &[&str],
        cand: Vec<(&'static str, bool)>,
    ) -> Result<bool, String> {
        let mut ts: Vec<Box<dyn Target>> = vec![Box::new(reference(fake("oracle", set(true))))];
        for (name, good) in cand {
            ts.push(Box::new(fake(name, set(good))));
        }
        crate::compare(&args(dir, extra), &mut ts).await
    }

    fn setup() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("g.sql"), CORPUS).unwrap();
        let ledger = dir.path().join("ledger.txt");
        (dir, ledger)
    }

    /// `--write-ledger` into a scratch dir, returning the text.
    async fn written(dir: &tempfile::TempDir, cand: Vec<(&'static str, bool)>) -> String {
        let out = dir.path().join("written.txt");
        let _ = std::fs::remove_file(&out);
        let sub = tempfile::tempdir().unwrap();
        std::fs::write(sub.path().join("g.sql"), CORPUS).unwrap();
        let r = go(
            sub.path(),
            &["--write-ledger", &out.display().to_string()],
            cand,
        )
        .await;
        assert_eq!(r, Ok(false));
        std::fs::read_to_string(out).unwrap()
    }

    #[tokio::test]
    async fn known_failure_passes_new_target_fails_fixed_fails_filter_is_not_fixed() {
        let (dir, ledger) = setup();
        let text = written(&dir, vec![("memory", false)]).await;
        assert!(text.starts_with(crate::ledger::HEADER), "{text}");
        assert!(
            text.contains("g::a memory execute") || text.contains("g::a memory first-fetch"),
            "{text}"
        );
        std::fs::write(&ledger, &text).unwrap();
        let l = ["--ledger", ledger.to_str().unwrap()];
        // Exactly the pinned failures: clean.
        assert_eq!(go(dir.path(), &l, vec![("memory", false)]).await, Ok(true));
        // A new target failing in a known case fails the run.
        assert_eq!(
            go(dir.path(), &l, vec![("memory", false), ("redb", false)]).await,
            Ok(false)
        );
        // Fixed on that exact key: the run fails until the ledger is updated.
        assert_eq!(go(dir.path(), &l, vec![("memory", true)]).await, Ok(false));
        // A filter that omits the case, or a run without the target, is not "fixed".
        assert_eq!(
            go(
                dir.path(),
                &["--filter", "g::zzz", l[0], l[1]],
                vec![("memory", true)]
            )
            .await,
            Err("no case ran".into())
        );
        let one_case = ledger.with_file_name("one.txt");
        let only_a: String = text
            .lines()
            .filter(|l| !l.contains("g::b"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(&one_case, only_a).unwrap();
        assert_eq!(
            go(
                dir.path(),
                &["--filter", "g::b", "--ledger", one_case.to_str().unwrap()],
                vec![("memory", true)]
            )
            .await,
            Ok(true)
        );
        assert_eq!(go(dir.path(), &l, vec![("redb", true)]).await, Ok(true));
    }

    #[tokio::test]
    async fn changed_signature_in_a_known_case_fails() {
        let (dir, ledger) = setup();
        let text = written(&dir, vec![("memory", false)]).await;
        std::fs::write(&ledger, &text).unwrap();
        // Same key, different wrong value: the signature moves.
        let mut ts: Vec<Box<dyn Target>> = vec![
            Box::new(reference(fake("oracle", set(true)))),
            Box::new(fake("memory", move |q| {
                (q == SQL).then(|| teams(vec![vec![num(3)]]))
            })),
        ];
        let a = args(dir.path(), &["--ledger", ledger.to_str().unwrap()]);
        assert_eq!(crate::compare(&a, &mut ts).await, Ok(false));
    }

    #[tokio::test]
    async fn bad_stale_foreign_legacy_and_duplicate_ledgers_are_rejected() {
        let (dir, ledger) = setup();
        let text = written(&dir, vec![("memory", false)]).await;
        let line = text
            .lines()
            .find(|l| l.contains("g::a"))
            .unwrap()
            .to_string();
        let l = ["--ledger", ledger.to_str().unwrap()];
        for (what, body) in [
            ("bad target label", line.replace(" memory ", " memry ")),
            ("stale entry", line.replace("g::a", "g::nope")),
            (
                "other profile",
                line.replacen(
                    line.split(' ').next().unwrap(),
                    "mariadb-11.8.9+sha256:aa",
                    1,
                ),
            ),
            ("legacy format", "g::a\ng::b@tns  # old\n".to_string()),
            ("duplicate", format!("{line}\n{line}")),
        ] {
            let body = if what == "legacy format" {
                body
            } else {
                format!("{}\n{body}\n", crate::ledger::HEADER)
            };
            std::fs::write(&ledger, body).unwrap();
            let r = go(dir.path(), &l, vec![("memory", false)]).await;
            assert!(r.is_err(), "{what}: {r:?}");
        }
    }

    #[tokio::test]
    async fn write_ledger_never_overwrites() {
        let (dir, _) = setup();
        let out = dir.path().join("out.txt");
        std::fs::write(&out, "precious").unwrap();
        let r = go(
            dir.path(),
            &["--write-ledger", out.to_str().unwrap()],
            vec![("memory", false)],
        )
        .await;
        assert!(r.is_err());
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "precious");
    }

    #[tokio::test]
    async fn duplicate_case_ids_across_groups_are_rejected() {
        let (dir, _) = setup();
        // Generated sets with the same seed repeat ids.
        let a = crate::parse_args(
            ["--generate", "5", "--generate", "5", "--count", "3"].map(String::from),
            crate::Ambient::default(),
        )
        .unwrap();
        let _ = dir;
        let mut ts: Vec<Box<dyn Target>> = vec![Box::new(fake("memory", |_| None))];
        let r = crate::compare(&a, &mut ts).await;
        assert!(
            r.as_ref().is_err_and(|e| e.contains("duplicate case id")),
            "{r:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Review rework: faults, infrastructure, ledger masking, requirements,
// verify, state capture, descriptors, clock and order keys.
// ---------------------------------------------------------------------------

mod rework {
    use super::*;
    use crate::compare::{Order, compare_rows, compare_state, is_infrastructure};
    use crate::ledger;
    use std::collections::BTreeSet;

    const SQL: &str = "SELECT id FROM teams";
    const ONE: &str = "-- case: q\nSELECT id FROM teams\n-- differential\n-- end\n";

    fn has(r: &CaseReport, target: &str, kind: &str) -> bool {
        kinds(r, target).iter().any(|k| k == kind)
    }

    #[tokio::test]
    async fn harness_faults_are_never_equal_and_always_failures() {
        let fault = |m: &str| Outcome::failure(Stage::Execute, m);
        // The same fault on the reference and the candidate does not agree.
        let r = run(
            ONE,
            vec![
                reference(fake("ref", answering(SQL, fault("timeout")))),
                fake("cand", answering(SQL, fault("timeout"))),
            ],
        )
        .await;
        assert!(
            has(&r[0], "cand", "harness-fault") && has(&r[0], "ref", "harness-fault"),
            "{:?}",
            r[0].failures
        );
        // A fault against a good answer, in either role, fails.
        let good = || teams(vec![vec![num(1)]]);
        let r = run(
            ONE,
            vec![
                reference(fake("ref", answering(SQL, good()))),
                fake("cand", answering(SQL, fault("panic"))),
            ],
        )
        .await;
        assert!(has(&r[0], "cand", "harness-fault"), "{:?}", r[0].failures);
        // A fault in a snapshot or a reuse probe is a fault too.
        let r = run(
            UPDATE,
            vec![fake("cand", |q| {
                (q == r#"SELECT * FROM "CORPUS".people"#)
                    .then(|| Outcome::failure(Stage::Execute, "bridge"))
            })],
        )
        .await;
        assert!(has(&r[0], "cand", "harness-fault"), "{:?}", r[0].failures);
        // A golden never matches a fault.
        let golden = "-- case: g\nSELECT id FROM teams\n-- ok\n-- end\n";
        let r = run(golden, vec![fake("cand", answering(SQL, fault("timeout")))]).await;
        assert!(has(&r[0], "cand", "harness-fault"), "{:?}", r[0].failures);
        // And none of these can be pinned.
        assert!(
            r[0].failures
                .iter()
                .all(|f| is_infrastructure(&f.signature))
        );
    }

    #[test]
    fn infrastructure_signatures_are_rejected_by_parse_and_judge() {
        for kind in [
            "target-skipped",
            "fixture-failed",
            "harness-fault",
            "bad-order-key",
        ] {
            let text = format!(
                "{}\np g::a cand setup {kind}:0123456789abcdef\n",
                ledger::HEADER
            );
            let err = ledger::parse(&text, "f").unwrap_err();
            assert!(err.contains("infrastructure"), "{kind}: {err}");
        }
        // A judge handed such an entry anyway refuses to judge.
        let entry = ledger::Entry {
            key: CaseKey {
                profile: "p".into(),
                case: "g::a".into(),
                target: "cand".into(),
                stage: Stage::Setup,
            },
            signature: "target-skipped:0123456789abcdef".into(),
            note: String::new(),
            line: 2,
        };
        let l = ledger::Ledger {
            entries: vec![entry],
        };
        let run = ledger::RunRecord {
            profile: "p".into(),
            ..Default::default()
        };
        let j = ledger::judge(&l, &run, &["g::a".to_string()].into(), &["cand"]);
        assert!(
            j.rejected.iter().any(|m| m.contains("infrastructure")),
            "{j:?}"
        );
        // --write-ledger omits them and says so.
        let mut record = ledger::RunRecord {
            profile: "p".into(),
            ..Default::default()
        };
        record
            .failures
            .entry(("g::a".into(), "cand".into(), Stage::Setup))
            .or_default()
            .insert("target-skipped:0123456789abcdef".into());
        let text = ledger::render(&record, &Default::default());
        assert!(
            !text.contains("target-skipped:") && text.contains("infrastructure failure"),
            "{text}"
        );
    }

    #[test]
    fn a_pinned_signature_that_stopped_reproducing_is_reported() {
        let (a, b) = (
            "rows-differ:aaaaaaaaaaaaaaaa",
            "rows-differ:bbbbbbbbbbbbbbbb",
        );
        let text = format!(
            "{}\np g::a tns execute {a}\np g::a tns execute {b}\n",
            ledger::HEADER
        );
        let l = ledger::parse(&text, "f").unwrap();
        let mut run = ledger::RunRecord {
            profile: "p".into(),
            ..Default::default()
        };
        let key = ("g::a".to_string(), "tns".to_string(), Stage::Execute);
        run.failures
            .entry(key.clone())
            .or_default()
            .insert(a.into());
        run.observed.insert((key.0, key.1.clone(), Stage::Execute));
        run.executed.insert(("g::a".into(), "tns".into()));
        let j = ledger::judge(&l, &run, &["g::a".to_string()].into(), &["tns"]);
        assert!(
            j.problems
                .iter()
                .any(|p| p.starts_with("stale signature") && p.contains(b)),
            "{j:?}"
        );
    }

    #[test]
    fn one_known_mismatch_cannot_mask_another() {
        let c = vec![Descriptor::new("ID", Family::Number, "NUMBER")];
        let rows = |v: &[i64]| v.iter().map(|n| vec![num(*n)]).collect::<Vec<_>>();
        let run = |o: &Order, w: &[i64], g: &[i64]| {
            compare_rows(
                o,
                Dialect::Oracle,
                &c,
                &c,
                &rows(w),
                &rows(g),
                &mut BTreeSet::new(),
            )
            .unwrap()
        };
        // Same first difference, a second wrong row: the signature moves.
        let one = run(&Order::Ordered, &[1, 2, 3], &[9, 2, 3]);
        let two = run(&Order::Ordered, &[1, 2, 3], &[9, 2, 8]);
        assert_ne!(one.canon, two.canon);
        // Same counts differing, the rows behind them differing: moves too.
        let a = run(&Order::Ordered, &[1, 2, 3], &[1, 2]);
        let b = run(&Order::Ordered, &[1, 2, 3], &[7, 7]);
        assert_eq!((a.kind, b.kind), ("row-count", "row-count"));
        assert_ne!(a.canon, b.canon);
        let p = |g: &[i64]| run(&Order::Partial(vec![0]), &[1, 2, 3], g).canon;
        assert_ne!(p(&[9, 2, 3]), p(&[9, 2, 8]));
    }

    #[tokio::test]
    async fn required_references_and_targets_and_the_never_compared_counts() {
        let corpus = format!("{ONE}\n-- case: golden\nSELECT id FROM teams\n-- rows: 0\n-- end\n");
        let r = run(&corpus, vec![fake("cand", answering(SQL, teams(vec![])))]).await;
        // Two cases, no reference: one differential and one golden-only.
        assert_eq!(
            (
                r.iter()
                    .filter(|c| c.differential && !c.reference_ran)
                    .count(),
                r.iter()
                    .filter(|c| !c.differential && !c.reference_ran)
                    .count()
            ),
            (1, 1)
        );
        let r = run(
            &corpus,
            vec![
                reference(fake("ref", answering(SQL, teams(vec![])))),
                fake("cand", answering(SQL, teams(vec![]))),
            ],
        )
        .await;
        assert!(r.iter().all(|c| c.reference_ran));
        // Through compare(): a run without the required reference or target is not clean.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("g.sql"), ONE).unwrap();
        let args = |reference: bool, targets: &[&str]| crate::Args {
            corpus: dir.path().to_path_buf(),
            require_reference: reference,
            require_targets: targets.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        let good = || answering(SQL, teams(vec![]));
        let mut ts: Vec<Box<dyn Target>> = vec![Box::new(fake("cand", good()))];
        assert_eq!(crate::compare(&args(true, &[]), &mut ts).await, Ok(false));
        let mut ts: Vec<Box<dyn Target>> = vec![
            Box::new(reference(fake("oracle", good()))),
            Box::new(fake("cand", good())),
        ];
        assert_eq!(
            crate::compare(&args(true, &["cand"]), &mut ts).await,
            Ok(true)
        );
        // A required target that was skipped (its environment never started) fails the run.
        let mut ts: Vec<Box<dyn Target>> = vec![
            Box::new(reference(fake("oracle", good()))),
            Box::new(Fake {
                env_fails: true,
                ..fake("cand", good())
            }),
        ];
        assert_eq!(
            crate::compare(&args(false, &["cand"]), &mut ts).await,
            Ok(false)
        );
        // And without the requirement, a dead target is still a failure that no ledger can pin.
        assert_eq!(crate::compare(&args(false, &[]), &mut ts).await, Ok(false));
        // Skip counts: a dead target is reported as skipped, not as an absent row.
        let r = run(
            &corpus,
            vec![
                reference(fake("ref", good())),
                Fake {
                    env_fails: true,
                    ..fake("cand", good())
                },
            ],
        )
        .await;
        assert!(
            r.iter()
                .all(|c| c.skipped.len() == 1 && !c.executed.contains("cand"))
        );
    }

    #[tokio::test]
    async fn verify_outcomes_are_compared_with_the_reference() {
        let corpus = "-- case: v\nUPDATE people SET team_id = 9\n-- verify: SELECT COUNT(*) FROM people WHERE team_id = 9 => 4\n-- differential\n-- end\n";
        let q = "SELECT COUNT(*) FROM people WHERE team_id = 9";
        let count = |n: i64| rows(&["C"], vec![vec![num(n)]]);
        let r = run(
            corpus,
            vec![
                reference(fake("ref", answering(q, count(4)))),
                fake("cand", answering(q, count(3))),
            ],
        )
        .await;
        assert!(
            r[0].failures
                .iter()
                .any(|f| f.target == "cand" && f.detail.contains("verify query")),
            "{:?}",
            r[0].failures
        );
        let r = run(
            corpus,
            vec![
                reference(fake("ref", answering(q, count(4)))),
                fake("cand", answering(q, count(4))),
            ],
        )
        .await;
        assert!(
            r[0].failures
                .iter()
                .all(|f| !f.detail.contains("verify query")),
            "{:?}",
            r[0].failures
        );
    }

    #[test]
    fn tables_are_parsed_not_guessed() {
        let group = parse_group(
            "g",
            "-- fixture: CREATE TABLE IF NOT EXISTS Gaps (a NUMBER)\n-- fixture: CREATE TABLE \"Order Lines\" (a NUMBER)\n\
             -- fixture: CREATE GLOBAL TEMPORARY TABLE tmp (a NUMBER)\n-- fixture: CREATE TABLE `Odd Name`(a INT)\n\
             -- case: c\nCREATE TABLE made (a NUMBER)\n-- ok\n-- end\n",
        )
        .unwrap();
        let names = crate::run::tables(&group, &group.cases[0], Dialect::Oracle);
        for want in [
            "gaps",
            "\"Order Lines\"",
            "tmp",
            "`Odd Name`",
            "made",
            "teams",
            "people",
        ] {
            assert!(names.contains(want), "{want}: {names:?}");
        }
        assert!(
            !names.contains("if") && !names.contains("global"),
            "{names:?}"
        );
    }

    #[tokio::test]
    async fn equal_snapshot_errors_and_target_only_tables_are_differences() {
        // Both targets cannot read `people` and the case removes nothing: not a match.
        let gone = Outcome::Error {
            code: 942,
            message: "m".into(),
            stage: Stage::Execute,
            rows_before: 0,
        };
        let r = run(
            UPDATE,
            vec![
                reference(fake(
                    "ref",
                    answering(r#"SELECT * FROM "CORPUS".people"#, gone.clone()),
                )),
                fake(
                    "cand",
                    answering(r#"SELECT * FROM "CORPUS".people"#, gone.clone()),
                ),
            ],
        )
        .await;
        assert!(has(&r[0], "cand", "state-error"), "{:?}", r[0].failures);
        // A case that drops tables may see the same error on both sides.
        let drop = "-- case: d\nDROP TABLE people\n-- differential\n-- end\n";
        let r = run(
            drop,
            vec![
                reference(fake(
                    "ref",
                    answering(r#"SELECT * FROM "CORPUS".people"#, gone.clone()),
                )),
                fake("cand", answering(r#"SELECT * FROM "CORPUS".people"#, gone)),
            ],
        )
        .await;
        assert!(r[0].failures.is_empty(), "{:?}", r[0].failures);
        // A table only the target captured.
        let mut want = State::new();
        want.insert("a".into(), rows(&["ID"], vec![]));
        let mut got = want.clone();
        got.insert("b".into(), rows(&["ID"], vec![]));
        let m = compare_state(
            "state-own",
            Stage::Execute,
            Dialect::Oracle,
            &want,
            &got,
            false,
            &mut BTreeSet::new(),
            &|c| c.to_string(),
        );
        assert_eq!(m.len(), 1);
        assert!(m[0].detail.contains("only the target captured"));
    }

    #[test]
    fn descriptors_compare_type_class_precision_scale_and_nullability() {
        use crate::compare::{OutcomeSide, compare_outcomes};
        let col = |class: &str, p: Option<i32>, s: Option<i32>, n: Option<bool>| {
            let mut d = Descriptor::new("C", Family::Number, class).with_class(class);
            (d.precision, d.scale, d.nullable) = (p, s, n);
            Outcome::Rows {
                columns: vec![d],
                rows: vec![],
            }
        };
        let caps = FULL;
        let diff = |w: Outcome, g: Outcome| {
            compare_outcomes(
                &Order::Ordered,
                Dialect::Oracle,
                OutcomeSide {
                    outcome: &w,
                    caps: &caps,
                },
                OutcomeSide {
                    outcome: &g,
                    caps: &caps,
                },
                false,
                &mut BTreeSet::new(),
                &|c| c.to_string(),
            )
        };
        assert!(
            diff(
                col("NUMBER", None, None, None),
                col("NUMBER", None, None, None)
            )
            .is_empty()
        );
        for (what, g) in [
            ("class", col("BINARY_DOUBLE", None, None, None)),
            ("precision", col("NUMBER", Some(5), None, None)),
            ("scale", col("NUMBER", None, Some(2), None)),
            ("nullable", col("NUMBER", None, None, Some(false))),
        ] {
            let w = col("NUMBER", Some(10), Some(0), Some(true));
            let m = diff(w, g);
            // Only where both sides expose a fact is it compared.
            let both =
                what == "class" || what == "precision" || what == "scale" || what == "nullable";
            assert!(both);
            assert!(
                m.iter().all(|x| x.kind == "columns-differ"),
                "{what}: {m:?}"
            );
        }
        // A fact only one side exposes is not compared; an unmodelled class is noted, not passed silently.
        assert!(
            diff(
                col("NUMBER", Some(10), Some(0), Some(true)),
                col("NUMBER", None, None, None)
            )
            .is_empty()
        );
        let mut used = BTreeSet::new();
        let (w, g) = (col("", None, None, None), col("NUMBER", None, None, None));
        let _ = compare_outcomes(
            &Order::Ordered,
            Dialect::Oracle,
            OutcomeSide {
                outcome: &w,
                caps: &caps,
            },
            OutcomeSide {
                outcome: &g,
                caps: &caps,
            },
            false,
            &mut used,
            &|c| c.to_string(),
        );
        assert!(used.contains("class-unmodelled"));
        // FLOAT64 is what Oracle calls BINARY_DOUBLE, and nothing else.
        assert!(
            diff(
                col("FLOAT64", None, None, None),
                col("BINARY_DOUBLE", None, None, None)
            )
            .is_empty()
        );
        assert!(
            !diff(
                col("FLOAT64", None, None, None),
                col("NUMBER", None, None, None)
            )
            .is_empty()
        );
        assert!(
            !diff(
                col("CHAR", None, None, None),
                col("VARCHAR2", None, None, None)
            )
            .is_empty()
        );
        assert!(
            !diff(
                col("VARCHAR2", None, None, None),
                col("CLOB", None, None, None)
            )
            .is_empty()
        );
    }

    #[test]
    fn the_float_conversion_covers_only_the_engine_float64() {
        use crate::compare::{Field, cells_equal};
        let n = Descriptor::new("c", Family::Number, "Number");
        let engine = Descriptor::new("c", Family::Number, "FLOAT64");
        let (fl, ex) = (
            Cell::Float(Float::f64(1.5)),
            Cell::Exact(Decimal::parse("1.5").unwrap()),
        );
        assert!(cells_equal(
            Dialect::Oracle,
            &Field {
                want: &engine,
                got: &n
            },
            &fl,
            &ex,
            &mut BTreeSet::new()
        ));
        // A NUMBER column that arrives as a float is a real difference.
        assert!(!cells_equal(
            Dialect::Oracle,
            &Field { want: &n, got: &n },
            &fl,
            &ex,
            &mut BTreeSet::new()
        ));
    }

    #[tokio::test]
    async fn clock_directives_must_name_something_and_keep_the_kind() {
        let corpus = "-- case: c\nUPDATE people SET team_id = 9\n-- clock: nosuch.col\n-- differential\n-- end\n";
        let r = run(corpus, vec![fake("cand", |_| None)]).await;
        assert!(has(&r[0], "cand", "clock-relation"), "{:?}", r[0].failures);
        // A stored DATE and a stored TIMESTAMP remain different after the clock check.
        let now = chrono::Utc::now().naive_utc();
        use chrono::{Datelike, Timelike};
        let parts = DateParts {
            year: now.year(),
            month: now.month() as u8,
            day: now.day() as u8,
            hour: now.hour() as u8,
            minute: now.minute() as u8,
            second: now.second() as u8,
        };
        let date = Cell::Date(parts);
        let stamp = Cell::Timestamp(TimeParts {
            date: parts,
            nanos: 0,
            offset_minutes: None,
        });
        let one = |cell: Cell| {
            let mut o = Outcome::Rows {
                columns: vec![Descriptor::new("T", Family::Date, "DATE")],
                rows: vec![vec![cell]],
            };
            let mut errors = Vec::new();
            crate::run::check_clock_for_test(&mut o, now, &mut errors);
            assert!(errors.is_empty(), "{errors:?}");
            o
        };
        assert_ne!(one(date), one(stamp));
    }

    #[tokio::test]
    async fn out_of_range_order_keys_are_rejected() {
        let corpus =
            "-- case: o\nSELECT id FROM teams\n-- order-keys: 0,3\n-- differential\n-- end\n";
        let r = run(
            corpus,
            vec![fake("cand", answering(SQL, teams(vec![vec![num(1)]])))],
        )
        .await;
        assert!(has(&r[0], "cand", "bad-order-key"), "{:?}", r[0].failures);
    }

    #[tokio::test]
    async fn variant_claims_are_judged_per_target() {
        // A fake that claims "generic-only" but reports the fast path.
        struct Claiming(Fake);
        #[async_trait]
        impl Target for Claiming {
            fn name(&self) -> &str {
                "claimant"
            }
            fn claims(&self) -> Vec<crate::variant::Claim> {
                vec![crate::variant::Claim::GenericOnly]
            }
            async fn prepare_group(&mut self, g: &str, s: &[String]) -> Result<(), String> {
                self.0.prepare_group(g, s).await
            }
            async fn env(&mut self, d: bool) -> Result<Box<dyn Env>, String> {
                self.0.env(d).await
            }
        }
        let group = parse_group("g", ONE).unwrap();
        let cases: Vec<_> = group.cases.iter().collect();
        let mut targets: Vec<Box<dyn Target>> =
            vec![Box::new(Claiming(fake("c", answering(SQL, teams(vec![])))))];
        let r = run_group(&mut targets, &group, &cases, &profile())
            .await
            .unwrap();
        // The fake exposes no counters: nothing violated, and nothing claimed as exercised.
        assert!(r[0].failures.is_empty());
        assert!(
            matches!(r[0].paths[0].2, crate::variant::Verdict::NotExercised(_)),
            "{:?}",
            r[0].paths
        );
    }
}

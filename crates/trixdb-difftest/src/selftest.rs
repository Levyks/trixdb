//! Harness selftests through the production path: scripted targets go through
//! `run_group` (and `compare` for the ledger), the same code a real run uses.
//! They prove the harness detects what it must and tolerates what it may.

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

const FULL: Caps = Caps { prepare: false, first_fetch: true, later_fetch: true, fetch_rows: Some(10) };

fn fake(name: &'static str, script: impl Fn(&str) -> Option<Outcome> + Send + Sync + 'static) -> Fake {
    Fake { name, reference: false, caps: FULL, script: Arc::new(script), env_fails: false, fixture_fails: false }
}

fn desc(name: &str) -> Descriptor {
    Descriptor::new(name, Family::Number, "NUMBER")
}
fn num(v: i64) -> Cell {
    Cell::Exact(Decimal::from_i64(v))
}
fn rows(cols: &[&str], data: Vec<Vec<Cell>>) -> Outcome {
    Outcome::Rows { columns: cols.iter().map(|c| desc(c)).collect(), rows: data }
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
        Ok(Box::new(FakeConn { script: self.script.clone(), caps: self.caps }))
    }
    async fn durable(&mut self) -> Result<Option<Box<dyn Conn>>, String> {
        Ok(Some(Box::new(FakeConn { script: self.script.clone(), caps: self.caps })))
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
        self.reference
            .then(|| ServerBuild { product: "fake".into(), version: "1".into(), image_digest: None })
    }
    async fn prepare_group(&mut self, _group: &str, _seed: &[String]) -> Result<(), String> {
        if self.fixture_fails { Err("fixture rejected".into()) } else { Ok(()) }
    }
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        if self.env_fails {
            return Err("cannot start".into());
        }
        Ok(Box::new(FakeEnv { script: self.script.clone(), caps: self.caps }))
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
    let mut boxed: Vec<Box<dyn Target>> = targets.into_iter().map(|t| Box::new(t) as Box<dyn Target>).collect();
    run_group(&mut boxed, &group, &cases, &profile()).await.expect("run_group")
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
    Fake { reference: true, ..f }
}

const QUERY: &str = "-- case: q\nSELECT id FROM teams\n-- differential\n-- end\n";
const ORDERED: &str = "-- case: q\nSELECT id FROM teams ORDER BY id\n-- differential\n-- end\n";
const UPDATE: &str = "-- case: u\nUPDATE people SET team_id = 9\n-- differential\n-- end\n";

fn answering(sql: &'static str, outcome: Outcome) -> impl Fn(&str) -> Option<Outcome> + Send + Sync + 'static {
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
            reference(fake("ref", answering("SELECT id FROM teams", teams(vec![vec![num(1)]])))),
            fake("cand", answering("SELECT id FROM teams", teams(vec![vec![num(1)]]))),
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
        ("scale is part of an Oracle value only through the table", teams(vec![vec![Cell::Bytes(vec![1])]])),
        ("bool for number in Oracle", teams(vec![vec![Cell::Bool(true)]])),
    ] {
        let r = run(
            QUERY,
            vec![
                reference(fake("ref", answering("SELECT id FROM teams", want.clone()))),
                fake("cand", answering("SELECT id FROM teams", got)),
            ],
        )
        .await;
        assert_eq!(kinds(&r[0], "cand"), ["rows-differ"], "{what}: {:?}", r[0].failures);
    }
}

#[tokio::test]
async fn declared_conversion_is_allowed_and_counted() {
    // Oracle NUMBER has no display scale: 1.50 and 1.5 are one value.
    let r = run(
        QUERY,
        vec![
            reference(fake("ref", answering("SELECT id FROM teams", teams(vec![vec![Cell::Exact(Decimal::parse("1.5").unwrap())]])))),
            fake("cand", answering("SELECT id FROM teams", teams(vec![vec![Cell::Exact(Decimal::parse("1.50").unwrap())]]))),
        ],
    )
    .await;
    assert!(r[0].failures.is_empty(), "{:?}", r[0].failures);
    assert_eq!(r[0].conversions.get("oracle-number-scale"), Some(&1));
}

#[tokio::test]
async fn null_versus_text_null_and_empty_is_detected() {
    let text = |c: Cell| Outcome::Rows { columns: vec![Descriptor::new("S", Family::Char, "VARCHAR2")], rows: vec![vec![c]] };
    for (a, b) in [
        (Cell::Null, Cell::Text("NULL".into())),
        (Cell::Null, Cell::Text(String::new())),
        (Cell::Text("a\0b".into()), Cell::Text("ab".into())),
        (Cell::Text("a | b".into()), Cell::Text("a".into())),
    ] {
        let r = run(
            QUERY,
            vec![
                reference(fake("ref", answering("SELECT id FROM teams", text(a.clone())))),
                fake("cand", answering("SELECT id FROM teams", text(b.clone()))),
            ],
        )
        .await;
        assert_eq!(kinds(&r[0], "cand"), ["rows-differ"], "{a} vs {b}: {:?}", r[0].failures);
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
        let sql = if corpus == QUERY { "SELECT id FROM teams" } else { "SELECT id FROM teams ORDER BY id" };
        let r = run(
            corpus,
            vec![
                reference(fake("ref", answering(sql, one(want.clone())))),
                fake("cand", answering(sql, one(got.clone()))),
            ],
        )
        .await;
        assert_eq!(kinds(&r[0], "cand"), [kind], "{want:?} vs {got:?}: {:?}", r[0].failures);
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
            reference(fake("ref", answering("SELECT id FROM teams ORDER BY id", ab))),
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
    let r2 = |a: [(i64, i64); 3]| rows(&["ID", "N"], a.iter().map(|(x, y)| vec![num(*x), num(*y)]).collect());
    // Ties on the key may permute; the key sequence itself may not.
    let r = run(corpus, vec![
        reference(fake("ref", answering(sql, r2([(1, 10), (1, 11), (2, 12)])))),
        fake("cand", answering(sql, r2([(1, 11), (1, 10), (2, 12)]))),
    ]).await;
    assert!(r[0].failures.is_empty(), "{:?}", r[0].failures);
    let r = run(corpus, vec![
        reference(fake("ref", answering(sql, r2([(1, 10), (1, 11), (2, 12)])))),
        fake("cand", answering(sql, r2([(2, 12), (1, 10), (1, 11)]))),
    ]).await;
    assert_eq!(kinds(&r[0], "cand"), ["rows-differ"]);
}

#[tokio::test]
async fn erroneous_state_is_detected_even_when_the_statement_agrees() {
    let people = |v: i64| rows(&["ID", "TEAM_ID"], vec![vec![num(1), num(v)]]);
    let r = run(
        UPDATE,
        vec![
            reference(fake("ref", answering("SELECT * FROM people", people(9)))),
            fake("cand", answering("SELECT * FROM people", people(7))),
        ],
    )
    .await;
    let k = kinds(&r[0], "cand");
    for kind in ["state-own", "state-independent", "state-after-rollback", "state-published", "state-reopened"] {
        assert!(k.contains(&kind.to_string()), "{kind}: {:?}", r[0].failures);
    }
    assert!(r[0].failures.iter().all(|f| f.signature.starts_with("state-")), "only state differs");
    assert!(r[0].failures.iter().any(|f| f.stage == Stage::Execute && f.detail.contains("state-own")));
    assert!(r[0].failures.iter().any(|f| f.stage == Stage::Commit && f.detail.contains("state-published")), "{:?}", r[0].failures);
}

#[tokio::test]
async fn late_failure_is_detected() {
    let late = Outcome::Error { code: 1476, message: "divide".into(), stage: Stage::LaterFetch, rows_before: 3 };
    let r = run(
        QUERY,
        vec![
            reference(fake("ref", answering("SELECT id FROM teams", teams(vec![vec![num(1)]; 5])))),
            fake("cand", answering("SELECT id FROM teams", late)),
        ],
    )
    .await;
    assert_eq!(kinds(&r[0], "cand"), ["late-failure"], "{:?}", r[0].failures);
    assert_eq!(r[0].failures[0].stage, Stage::LaterFetch);
}

#[tokio::test]
async fn failure_stage_is_compared_only_where_both_drivers_expose_it() {
    let err = |stage| Outcome::Error { code: 942, message: "m".into(), stage, rows_before: 0 };
    // The reference's driver merges first fetch into execute: the same error
    // reported at either stage is one fact.
    let merged = Fake { caps: Caps { first_fetch: false, ..FULL }, ..reference(fake("ref", answering("SELECT id FROM teams", err(Stage::Execute)))) };
    let r = run(QUERY, vec![merged.clone(), fake("cand", answering("SELECT id FROM teams", err(Stage::FirstFetch)))]).await;
    assert!(r[0].failures.is_empty(), "{:?}", r[0].failures);
    // With both exposing stages, a different stage is a mismatch.
    let split = reference(fake("ref", answering("SELECT id FROM teams", err(Stage::Execute))));
    let r = run(QUERY, vec![split, fake("cand", answering("SELECT id FROM teams", err(Stage::FirstFetch)))]).await;
    assert_eq!(kinds(&r[0], "cand"), ["failure-stage"], "{:?}", r[0].failures);
}

#[tokio::test]
async fn skipped_target_and_fixture_failure_are_detected() {
    let good = || reference(fake("ref", answering("SELECT id FROM teams", teams(vec![]))));
    let r = run(QUERY, vec![good(), Fake { env_fails: true, ..fake("cand", |_| None) }]).await;
    assert_eq!(kinds(&r[0], "cand"), ["target-skipped"]);
    assert_eq!(r[0].skipped.len(), 1);
    assert!(!r[0].executed.contains("cand"));
    let r = run(QUERY, vec![good(), Fake { fixture_fails: true, ..fake("cand", |_| None) }]).await;
    assert_eq!(kinds(&r[0], "cand"), ["fixture-failed"]);
}

#[tokio::test]
async fn failed_setup_and_unusable_session_are_detected() {
    let corpus = "-- case: s\n-- setup: CREATE TABLE x (a NUMBER)\nSELECT id FROM teams\n-- differential\n-- end\n";
    let err = Outcome::Error { code: 955, message: "exists".into(), stage: Stage::Execute, rows_before: 0 };
    let r = run(corpus, vec![fake("cand", move |q| {
        (q == "CREATE TABLE x (a NUMBER)").then(|| err.clone())
    })]).await;
    assert!(kinds(&r[0], "cand").contains(&"setup-failed".to_string()), "{:?}", r[0].failures);
    let r = run(QUERY, vec![fake("cand", |q| q.starts_with("SELECT 1").then(|| Outcome::failure(Stage::Execute, "dead")))]).await;
    assert!(kinds(&r[0], "cand").contains(&"session-not-reusable".to_string()));
}

#[tokio::test]
async fn clock_relation_checks_only_the_declared_column() {
    let corpus = "-- case: c\nSELECT SYSDATE, id FROM teams\n-- clock: 0\n-- differential\n-- end\n";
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
    let r = run(corpus, vec![reference(fake("ref", answering(sql, at(0, 1)))), fake("cand", answering(sql, at(0, 1)))]).await;
    assert!(r[0].failures.is_empty(), "{:?}", r[0].failures);
    // A different value in the undeclared column is still a mismatch.
    let r = run(corpus, vec![reference(fake("ref", answering(sql, at(0, 1)))), fake("cand", answering(sql, at(0, 2)))]).await;
    assert_eq!(kinds(&r[0], "cand"), ["rows-differ"]);
    // The relation itself must hold: midnight a day ago is not "now".
    let stale = rows(&["SYSDATE", "ID"], vec![vec![Cell::Date(DateParts { year: 2001, month: 1, day: 1, hour: 0, minute: 0, second: 0 }), num(1)]]);
    let r = run(corpus, vec![fake("cand", answering(sql, stale))]).await;
    assert!(kinds(&r[0], "cand").contains(&"clock-relation".to_string()), "{:?}", r[0].failures);
}

#[tokio::test]
async fn golden_goes_through_the_legacy_renderer_with_explicit_rules() {
    let corpus = "-- case: g\nSELECT s FROM teams ORDER BY s\n-- expect:\nNULL\n-- end\n";
    let sql = "SELECT s FROM teams ORDER BY s";
    let one = |c: Cell| Outcome::Rows { columns: vec![Descriptor::new("S", Family::Char, "VARCHAR2")], rows: vec![vec![c]] };
    let r = run(corpus, vec![fake("cand", answering(sql, one(Cell::Null)))]).await;
    assert!(r[0].failures.is_empty(), "{:?}", r[0].failures);
    // The text 'NULL' is not a legacy NULL.
    let r = run(corpus, vec![fake("cand", answering(sql, one(Cell::Text("NULL".into()))))]).await;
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

    async fn go(dir: &std::path::Path, extra: &[&str], cand: Vec<(&'static str, bool)>) -> Result<bool, String> {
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
        let r = go(sub.path(), &["--write-ledger", &out.display().to_string()], cand).await;
        assert_eq!(r, Ok(false));
        std::fs::read_to_string(out).unwrap()
    }

    #[tokio::test]
    async fn known_failure_passes_new_target_fails_fixed_fails_filter_is_not_fixed() {
        let (dir, ledger) = setup();
        let text = written(&dir, vec![("memory", false)]).await;
        assert!(text.starts_with(crate::ledger::HEADER), "{text}");
        assert!(text.contains("g::a memory execute") || text.contains("g::a memory first-fetch"), "{text}");
        std::fs::write(&ledger, &text).unwrap();
        let l = ["--ledger", ledger.to_str().unwrap()];
        // Exactly the pinned failures: clean.
        assert_eq!(go(dir.path(), &l, vec![("memory", false)]).await, Ok(true));
        // A new target failing in a known case fails the run.
        assert_eq!(go(dir.path(), &l, vec![("memory", false), ("redb", false)]).await, Ok(false));
        // Fixed on that exact key: the run fails until the ledger is updated.
        assert_eq!(go(dir.path(), &l, vec![("memory", true)]).await, Ok(false));
        // A filter that omits the case, or a run without the target, is not "fixed".
        assert_eq!(go(dir.path(), &["--filter", "g::zzz", l[0], l[1]], vec![("memory", true)]).await, Err("no case ran".into()));
        let one_case = ledger.with_file_name("one.txt");
        let only_a: String = text.lines().filter(|l| !l.contains("g::b")).collect::<Vec<_>>().join("\n") + "\n";
        std::fs::write(&one_case, only_a).unwrap();
        assert_eq!(go(dir.path(), &["--filter", "g::b", "--ledger", one_case.to_str().unwrap()], vec![("memory", true)]).await, Ok(true));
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
            Box::new(fake("memory", move |q| (q == SQL).then(|| teams(vec![vec![num(3)]])))),
        ];
        let a = args(dir.path(), &["--ledger", ledger.to_str().unwrap()]);
        assert_eq!(crate::compare(&a, &mut ts).await, Ok(false));
    }

    #[tokio::test]
    async fn bad_stale_foreign_legacy_and_duplicate_ledgers_are_rejected() {
        let (dir, ledger) = setup();
        let text = written(&dir, vec![("memory", false)]).await;
        let line = text.lines().find(|l| l.contains("g::a")).unwrap().to_string();
        let l = ["--ledger", ledger.to_str().unwrap()];
        for (what, body) in [
            ("bad target label", line.replace(" memory ", " memry ")),
            ("stale entry", line.replace("g::a", "g::nope")),
            ("other profile", line.replacen(line.split(' ').next().unwrap(), "mariadb-11.8.9+sha256:aa", 1)),
            ("legacy format", "g::a\ng::b@tns  # old\n".to_string()),
            ("duplicate", format!("{line}\n{line}")),
        ] {
            let body = if what == "legacy format" { body } else { format!("{}\n{body}\n", crate::ledger::HEADER) };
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
        let r = go(dir.path(), &["--write-ledger", out.to_str().unwrap()], vec![("memory", false)]).await;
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
        assert!(r.as_ref().is_err_and(|e| e.contains("duplicate case id")), "{r:?}");
    }
}

//! Execute one case on one target and judge the typed observations.
//!
//! Each target is observed in up to two passes on fresh environments: a
//! rollback pass (the statement, reuse, own and independent views, rollback,
//! reopen) and, for cases that can change state, a commit pass (commit,
//! published view, reopen). Judging is typed: see `compare.rs`.

use std::collections::{BTreeMap, BTreeSet};

use crate::case::{Case, ClockRef, Expect, Group, Step};
use crate::compare::*;
use crate::observe::*;
use crate::render::{legacy_row_matches, render_row};
use crate::target::{Conn, Env, Target};

/// Tables every group gets, with the rows the source corpus assumes.
const BASELINE_ORACLE: &[&str] = &[
    "CREATE TABLE teams (id NUMBER PRIMARY KEY, name VARCHAR2(255) NOT NULL)",
    "CREATE TABLE people (id NUMBER PRIMARY KEY, name VARCHAR2(255) NOT NULL, team_id NUMBER REFERENCES teams(id))",
    "INSERT INTO teams (id, name) VALUES (1, 'Engineering')",
    "INSERT INTO teams (id, name) VALUES (2, 'Sales')",
    "INSERT INTO teams (id, name) VALUES (3, 'Marketing')",
    "INSERT INTO people (id, name, team_id) VALUES (1, 'Ada', 1)",
    "INSERT INTO people (id, name, team_id) VALUES (2, 'Grace', 1)",
    "INSERT INTO people (id, name, team_id) VALUES (3, 'Linus', 2)",
    "INSERT INTO people (id, name, team_id) VALUES (4, 'Margaret', NULL)",
];

const BASELINE_MYSQL: &[&str] = &[
    "CREATE TABLE teams (id INT PRIMARY KEY, name VARCHAR(255) NOT NULL)",
    "CREATE TABLE people (id INT PRIMARY KEY, name VARCHAR(255) NOT NULL, team_id INT, FOREIGN KEY (team_id) REFERENCES teams(id))",
    "INSERT INTO teams (id, name) VALUES (1, 'Engineering')",
    "INSERT INTO teams (id, name) VALUES (2, 'Sales')",
    "INSERT INTO teams (id, name) VALUES (3, 'Marketing')",
    "INSERT INTO people (id, name, team_id) VALUES (1, 'Ada', 1)",
    "INSERT INTO people (id, name, team_id) VALUES (2, 'Grace', 1)",
    "INSERT INTO people (id, name, team_id) VALUES (3, 'Linus', 2)",
    "INSERT INTO people (id, name, team_id) VALUES (4, 'Margaret', NULL)",
];

/// The tables every group starts with, in the dialect under test.
pub fn baseline(dialect: Dialect) -> &'static [&'static str] {
    if dialect.is_mysql() { BASELINE_MYSQL } else { BASELINE_ORACLE }
}

pub fn error_label(code: u32, dialect: Dialect) -> String {
    if dialect.is_mysql() {
        format!("ERR-{code}")
    } else {
        format!("ORA-{code:05}")
    }
}

/// Which way a pass ends the session's transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Close {
    Rollback,
    Commit,
}

/// Everything one pass saw on one target.
#[derive(Debug)]
pub struct Observed {
    pub close: Close,
    pub caps: Caps,
    /// Statement that failed during setup, and what it said.
    pub setup_error: Option<(String, String)>,
    pub outcome: Outcome,
    pub verify: Option<Outcome>,
    pub reuse: Outcome,
    /// COMMIT or ROLLBACK of the case session.
    pub closing: Outcome,
    /// Tables as the case session sees them (uncommitted effects included).
    pub own: State,
    /// Tables as an independent session sees them before the case session ends.
    pub independent: State,
    /// A fresh session's view after the case session's ROLLBACK or COMMIT.
    pub after_close: State,
    /// A reopened or forked database's view after every session is gone.
    pub reopened: Option<State>,
    /// Clock relations that did not hold.
    pub relation_errors: Vec<String>,
}

/// A target's observation of a case: the rollback pass, plus the commit pass
/// for cases that can change state.
#[derive(Debug)]
pub struct Observation {
    pub rollback: Observed,
    pub commit: Option<Observed>,
}

fn tables(group: &Group, case: &Case, dialect: Dialect) -> BTreeSet<String> {
    let statements = group
        .fixtures
        .iter()
        .map(String::as_str)
        .chain(baseline(dialect).iter().copied())
        .chain(case.setup.iter().map(|s| match s {
            Step::Run(s) | Step::Tolerated(s) | Step::Concurrent(s) | Step::Hold(s) => s.as_str(),
        }))
        .chain([case.sql.as_str()]);
    let mut names = BTreeSet::new();
    for sql in statements {
        let words: Vec<&str> = sql.split_whitespace().collect();
        for (i, w) in words.iter().enumerate() {
            if w.eq_ignore_ascii_case("TABLE")
                && words.first().is_some_and(|f| f.eq_ignore_ascii_case("CREATE"))
            {
                if let Some(name) = words.get(i + 1) {
                    let name = name.split('(').next().unwrap_or(name);
                    names.insert(name.to_ascii_lowercase());
                }
                break;
            }
        }
    }
    names
}

async fn snapshot(conn: &mut dyn Conn, names: &BTreeSet<String>) -> State {
    let mut state = State::new();
    for name in names {
        let mut outcome = conn.run(&format!("SELECT * FROM {name}"), &[]).await;
        match &mut outcome {
            Outcome::Rows { rows, .. } => rows.sort(),
            // Only the code is comparable across engines.
            Outcome::Error { message, .. } => message.clear(),
            _ => {}
        }
        state.insert(name.clone(), outcome);
    }
    state
}

fn as_stage(outcome: Outcome, stage: Stage) -> Outcome {
    match outcome {
        Outcome::Error { code, message, rows_before, .. } => Outcome::Error { code, message, stage, rows_before },
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Clock relations
// ---------------------------------------------------------------------------

fn clock_ok(cell: &Cell, now: chrono::NaiveDateTime) -> bool {
    let (d, offset) = match cell {
        Cell::Date(d) => (*d, 0i64),
        Cell::Timestamp(t) => (t.date, i64::from(t.offset_minutes.unwrap_or(0))),
        _ => return false,
    };
    let at = chrono::NaiveDate::from_ymd_opt(d.year, u32::from(d.month), u32::from(d.day))
        .and_then(|date| date.and_hms_opt(u32::from(d.hour), u32::from(d.minute), u32::from(d.second)));
    // The local reading minus its offset is the UTC instant.
    at.is_some_and(|at| (now - (at - chrono::Duration::minutes(offset))).num_minutes().abs() < 60)
}

/// Check one declared clock column of a row set: every value must be a
/// datetime within an hour of the observer's clock. Checked cells become
/// [`Cell::ClockChecked`]; nothing else in the result is touched.
fn check_clock(outcome: &mut Outcome, column: ColumnRef<'_>, now: chrono::NaiveDateTime, label: &str, errors: &mut Vec<String>) {
    let Outcome::Rows { columns, rows } = outcome else { return };
    let index = match column {
        ColumnRef::Index(i) => Some(i),
        ColumnRef::Name(n) => columns.iter().position(|c| c.name.eq_ignore_ascii_case(n)),
    };
    let Some(i) = index.filter(|i| *i < columns.len()) else {
        errors.push(format!("{label}: clock column not in the result"));
        return;
    };
    for (n, row) in rows.iter_mut().enumerate() {
        if !clock_ok(&row[i], now) {
            errors.push(format!("{label}: row {n} value {} is not within an hour of the clock", row[i]));
        }
        row[i] = Cell::ClockChecked;
    }
}

#[derive(Clone, Copy)]
enum ColumnRef<'a> {
    Index(usize),
    Name(&'a str),
}

fn apply_clocks(case: &Case, obs: &mut Observed) {
    let now = chrono::Utc::now().naive_utc();
    let mut errors = Vec::new();
    for r in &case.clock {
        match r {
            ClockRef::Result(i) => check_clock(&mut obs.outcome, ColumnRef::Index(*i), now, "result", &mut errors),
            ClockRef::Stored { table, column } => {
                let views = [
                    ("own", Some(&mut obs.own)),
                    ("independent", Some(&mut obs.independent)),
                    ("after-close", Some(&mut obs.after_close)),
                    ("reopened", obs.reopened.as_mut()),
                ];
                for (view, state) in views {
                    if let Some(o) = state.and_then(|s| s.get_mut(table)) {
                        check_clock(o, ColumnRef::Name(column), now, &format!("{view} {table}.{column}"), &mut errors);
                    }
                }
            }
        }
    }
    obs.relation_errors = errors;
}

// ---------------------------------------------------------------------------
// Observing
// ---------------------------------------------------------------------------

pub async fn observe(
    env: &mut dyn Env,
    group: &Group,
    case: &Case,
    dialect: Dialect,
    close: Close,
) -> Result<Observed, String> {
    let mut main = env.connect().await?;
    let caps = main.caps();
    let mut other: Option<Box<dyn Conn>> = None;
    // Sessions that hold uncommitted locks until the case is over.
    let mut holders: Vec<Box<dyn Conn>> = Vec::new();
    let mut setup_error = None;
    for step in &case.setup {
        match step {
            Step::Run(sql) => {
                if let Outcome::Error { message, .. } = main.run(sql, &[]).await {
                    setup_error.get_or_insert((sql.clone(), message));
                }
            }
            Step::Tolerated(sql) => {
                main.run(sql, &[]).await;
            }
            Step::Hold(sql) => {
                let mut conn = env.connect().await?;
                if let Outcome::Error { message, .. } = conn.run(sql, &[]).await {
                    setup_error.get_or_insert((sql.clone(), message));
                }
                holders.push(conn);
            }
            Step::Concurrent(sql) => {
                let mut conn = env.connect().await?;
                if let Outcome::Error { message, .. } = conn.run(sql, &[]).await {
                    setup_error.get_or_insert((sql.clone(), message));
                }
                conn.run("COMMIT", &[]).await;
                other = Some(conn);
            }
        }
    }
    let outcome = main.run(&case.sql, &case.binds).await;
    let reuse = main.run(if dialect.is_mysql() { "SELECT 1" } else { "SELECT 1 FROM dual" }, &[]).await;
    let names = tables(group, case, dialect);
    let mutates = case.mutates();
    let (mut verify, mut own, mut independent, mut after_close) = (None, State::new(), State::new(), State::new());
    let closing;
    match close {
        Close::Rollback => {
            if mutates {
                own = snapshot(main.as_mut(), &names).await;
                if other.is_none() {
                    other = Some(env.connect().await?);
                }
                let other = other.as_mut().ok_or("no verify session")?;
                other.run("ROLLBACK", &[]).await;
                if let Some((sql, _)) = &case.verify {
                    verify = Some(other.run(sql, &[]).await);
                }
                independent = snapshot(other.as_mut(), &names).await;
            }
            closing = as_stage(main.run("ROLLBACK", &[]).await, Stage::Rollback);
            if mutates {
                // A fresh session, not the case session: the case may have
                // changed its own context (current schema, time zone).
                let mut fresh = env.connect().await?;
                fresh.run("ROLLBACK", &[]).await;
                after_close = snapshot(fresh.as_mut(), &names).await;
            }
        }
        Close::Commit => {
            own = snapshot(main.as_mut(), &names).await;
            closing = as_stage(main.run("COMMIT", &[]).await, Stage::Commit);
            let mut fresh = env.connect().await?;
            fresh.run("ROLLBACK", &[]).await;
            after_close = snapshot(fresh.as_mut(), &names).await;
        }
    }
    drop(main);
    drop(other);
    drop(holders);
    let reopened = match mutates {
        true => match env.durable().await? {
            Some(mut conn) => Some(snapshot(conn.as_mut(), &names).await),
            None => None,
        },
        false => None,
    };
    let mut observed = Observed {
        close,
        caps,
        setup_error,
        outcome,
        verify,
        reuse,
        closing,
        own,
        independent,
        after_close,
        reopened,
        relation_errors: Vec::new(),
    };
    apply_clocks(case, &mut observed);
    Ok(observed)
}

async fn observe_target(
    target: &mut dyn Target,
    group: &Group,
    case: &Case,
    dialect: Dialect,
    close: Close,
    dirty: bool,
) -> Result<Observed, String> {
    let mut env = target.env(dirty).await?;
    let observed = observe(env.as_mut(), group, case, dialect, close).await;
    env.close().await;
    observed
}

// ---------------------------------------------------------------------------
// Judging
// ---------------------------------------------------------------------------

fn lines(columns: &[Descriptor], rows: &[Vec<Cell>], dialect: Dialect) -> Vec<String> {
    let families: Vec<Family> = columns.iter().map(|c| c.family).collect();
    rows.iter().map(|r| render_row(r, &families, dialect)).collect()
}

fn show(rows: &[String]) -> String {
    let mut text: String = rows.iter().take(8).map(|r| format!("\n        {r}")).collect();
    if rows.len() > 8 {
        text.push_str(&format!("\n        … {} rows in all", rows.len()));
    }
    if rows.is_empty() {
        text.push_str(" (no rows)");
    }
    text
}

fn describe_legacy(outcome: &Outcome, dialect: Dialect) -> String {
    match outcome {
        Outcome::Rows { columns, rows } => format!("rows:{}", show(&lines(columns, rows, dialect))),
        other => describe(other, |c| error_label(c, dialect)),
    }
}

/// The authored golden, matched as legacy text against the typed outcome.
pub fn check_expectation(case: &Case, seen: &Observed, dialect: Dialect) -> Vec<Mismatch> {
    let got = &seen.outcome;
    // A failure stays at the stage the target reported; a wrong result is
    // attributed to where the target delivers rows.
    let stage = match got {
        Outcome::Error { stage, .. } => *stage,
        _ => delivery_stage(&seen.caps),
    };
    let ordered = case.is_ordered();
    let typed = |o: &Outcome| match o {
        Outcome::Rows { rows, .. } => rows.iter().map(|r| show_row(r)).collect::<Vec<_>>().join("\n"),
        other => format!("{other:?}"),
    };
    let fail = |want: String| {
        vec![Mismatch::new(
            stage,
            "golden-differs",
            format!("expected {want}; got {}", describe_legacy(got, dialect)),
            // The typed observed value, so a different wrong value is a
            // different signature.
            match got {
                Outcome::Error { code, .. } => format!("error({code})"),
                other => typed(other),
            },
        )]
    };
    let mut out = Vec::new();
    match (&case.expect, got) {
        (Expect::Differential, _) => {}
        (Expect::Ok, Outcome::Error { .. }) => out = fail("success".into()),
        (Expect::Ok, _) => {}
        (Expect::Rows(want), Outcome::Rows { columns, rows }) => {
            let families: Vec<Family> = columns.iter().map(|c| c.family).collect();
            let same = want.len() == rows.len()
                && if ordered {
                    rows.iter().zip(want).all(|(r, w)| legacy_row_matches(r, &families, dialect, w))
                } else {
                    let mut spare: Vec<&Vec<Cell>> = rows.iter().collect();
                    want.iter().all(|w| {
                        match spare.iter().position(|r| legacy_row_matches(r, &families, dialect, w)) {
                            Some(i) => {
                                spare.swap_remove(i);
                                true
                            }
                            None => false,
                        }
                    })
                };
            if !same {
                out = fail(format!("rows:{}", show(want)));
            }
        }
        (Expect::Rows(want), _) => out = fail(format!("rows:{}", show(want))),
        (Expect::RowRegex(pattern), Outcome::Rows { columns, rows }) => match regex::Regex::new(pattern) {
            Ok(re) if re.is_match(&lines(columns, rows, dialect).join("\n")) => {}
            _ => out = fail(format!("a row matching `{pattern}`")),
        },
        (Expect::RowRegex(pattern), _) => out = fail(format!("a row matching `{pattern}`")),
        (Expect::RowsExactly(n), Outcome::Rows { rows, .. }) if rows.len() == *n => {}
        (Expect::RowsExactly(n), _) => out = fail(format!("{n} rows")),
        (Expect::RowCount(n), Outcome::Affected(m)) if n == m => {}
        // DDL has no rows-affected count.
        (Expect::RowCount(0), Outcome::Done) => {}
        (Expect::RowCount(n), _) => out = fail(format!("{n} rows affected")),
        (Expect::Error(token), Outcome::Error { code, message, .. }) => {
            let token = token.split(" ~ ").next().unwrap_or(token).trim();
            let matched = match token
                .strip_prefix("ORA-")
                .or_else(|| token.strip_prefix("ERR-"))
                .and_then(|d| d.parse::<u32>().ok())
            {
                Some(want) => want == *code,
                None => message.to_ascii_lowercase().contains(&token.to_ascii_lowercase()),
            };
            if !matched {
                out = fail(format!("error {token}"));
            }
        }
        (Expect::Error(token), _) => out = fail(format!("error {token}")),
    }
    if let (Some((_, want)), Some(got)) = (&case.verify, &seen.verify) {
        let ok = match got {
            Outcome::Rows { columns, rows } => {
                let families: Vec<Family> = columns.iter().map(|c| c.family).collect();
                rows.first().is_some_and(|r| legacy_row_matches(r, &families, dialect, want))
            }
            _ => false,
        };
        if !ok {
            out.push(Mismatch::new(
                Stage::Execute,
                "verify-differs",
                format!("verify expected {want}; got {}", describe_legacy(got, dialect)),
                match got {
                    Outcome::Rows { rows, .. } => rows.first().map(|r| show_row(r)).unwrap_or_default(),
                    other => outcome_canon(other),
                },
            ));
        }
    }
    out
}

fn outcome_canon(o: &Outcome) -> String {
    match o {
        Outcome::Error { code, .. } => format!("error({code})"),
        Outcome::Rows { rows, .. } => format!("rows({})", rows.len()),
        Outcome::Affected(n) => format!("affected({n})"),
        Outcome::Done => "done".into(),
    }
}

/// Self-consistency checks that need no reference.
fn own_checks(seen: &Observation) -> Vec<Mismatch> {
    let mut out = Vec::new();
    for pass in std::iter::once(&seen.rollback).chain(seen.commit.as_ref()) {
        if let Some((sql, message)) = &pass.setup_error {
            out.push(Mismatch::new(
                Stage::Setup,
                "setup-failed",
                format!("setup `{sql}`: {message}"),
                sql.clone(),
            ));
        }
        for e in &pass.relation_errors {
            out.push(Mismatch::new(Stage::Execute, "clock-relation", format!("clock relation: {e}"), e.clone()));
        }
        let usable = matches!(
            &pass.reuse,
            Outcome::Rows { rows, .. } if rows.len() == 1 && rows[0] == [Cell::Exact(Decimal::from_i64(1))]
        );
        if !usable {
            out.push(Mismatch::new(
                Stage::Reuse,
                "session-not-reusable",
                format!("session not reusable: {}", describe(&pass.reuse, |c| format!("code {c}"))),
                outcome_canon(&pass.reuse),
            ));
        }
        let strict = |a: &State, b: &State| a != b;
        match pass.close {
            Close::Rollback => {
                if strict(&pass.after_close, &pass.independent) {
                    out.push(Mismatch::new(
                        Stage::Rollback,
                        "rollback-leaves-state",
                        "state after ROLLBACK differs from what an independent session saw".to_string(),
                        "after-rollback".to_string(),
                    ));
                }
                if let Some(reopened) = &pass.reopened
                    && strict(reopened, &pass.independent)
                {
                    out.push(Mismatch::new(
                        Stage::Rollback,
                        "reopen-differs",
                        "committed state changed after reopen/fork".to_string(),
                        "rollback-pass".to_string(),
                    ));
                }
            }
            Close::Commit => {
                if let Some(reopened) = &pass.reopened
                    && strict(reopened, &pass.after_close)
                {
                    out.push(Mismatch::new(
                        Stage::Commit,
                        "reopen-differs",
                        "committed state changed after reopen/fork".to_string(),
                        "commit-pass".to_string(),
                    ));
                }
            }
        }
    }
    out
}

/// Every observable difference between a target and the one it must match.
/// `strict` adds failure-stage comparison, which needs a reference whose
/// driver reports stages the same way.
pub fn diff(
    case: &Case,
    dialect: Dialect,
    want: &Observation,
    got: &Observation,
    strict: bool,
    used: &mut BTreeSet<&'static str>,
) -> Vec<Mismatch> {
    let label = move |c: u32| error_label(c, dialect);
    let mut out = compare_outcomes(
        &case.order(),
        dialect,
        OutcomeSide { outcome: &want.rollback.outcome, caps: &want.rollback.caps },
        OutcomeSide { outcome: &got.rollback.outcome, caps: &got.rollback.caps },
        strict,
        used,
        &label,
    );
    let (w, g) = (&want.rollback, &got.rollback);
    out.extend(compare_outcomes(
        &Order::Ordered,
        dialect,
        OutcomeSide { outcome: &w.closing, caps: &w.caps },
        OutcomeSide { outcome: &g.closing, caps: &g.caps },
        false,
        used,
        &label,
    ));
    for (kind, stage, a, b) in [
        ("state-own", Stage::Execute, &w.own, &g.own),
        ("state-independent", Stage::Execute, &w.independent, &g.independent),
        ("state-after-rollback", Stage::Rollback, &w.after_close, &g.after_close),
    ] {
        out.extend(compare_state(kind, stage, dialect, a, b, used, &label));
    }
    if let (Some(a), Some(b)) = (&w.reopened, &g.reopened) {
        out.extend(compare_state("state-reopened", Stage::Rollback, dialect, a, b, used, &label));
    }
    if let (Some(wc), Some(gc)) = (&want.commit, &got.commit) {
        out.extend(compare_outcomes(
            &Order::Ordered,
            dialect,
            OutcomeSide { outcome: &wc.closing, caps: &wc.caps },
            OutcomeSide { outcome: &gc.closing, caps: &gc.caps },
            false,
            used,
            &label,
        ));
        out.extend(compare_state("state-published", Stage::Commit, dialect, &wc.after_close, &gc.after_close, used, &label));
        if let (Some(a), Some(b)) = (&wc.reopened, &gc.reopened) {
            out.extend(compare_state("state-reopened", Stage::Commit, dialect, a, b, used, &label));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Reports
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub target: String,
    pub stage: Stage,
    pub signature: String,
    pub detail: String,
}

impl Failure {
    fn new(target: &str, m: Mismatch) -> Self {
        Self { target: target.into(), stage: m.stage, signature: m.signature(), detail: m.detail.clone() }
    }
    pub fn line(&self) -> String {
        format!("[{}] {}: {}  <{}>", self.target, self.stage.label(), self.detail, self.signature)
    }
}

#[derive(Clone, Debug, Default)]
pub struct CaseReport {
    pub id: String,
    pub failures: Vec<Failure>,
    /// Targets that ran the case.
    pub executed: BTreeSet<String>,
    /// `(target, stage)` pairs actually observed.
    pub observed: BTreeSet<(String, Stage)>,
    /// Targets that did not run the case, and why.
    pub skipped: Vec<(String, String)>,
    /// Conversions from the named table that equated cells, with counts.
    pub conversions: BTreeMap<&'static str, usize>,
}

/// Stages a pass actually observed, given what its driver exposes.
fn observed_stages(obs: &Observation) -> BTreeSet<Stage> {
    let mut stages: BTreeSet<Stage> = [Stage::Setup, Stage::Execute, Stage::Reuse, Stage::Rollback].into();
    let caps = &obs.rollback.caps;
    if caps.prepare {
        stages.insert(Stage::Prepare);
    }
    match &obs.rollback.outcome {
        Outcome::Rows { .. } => {
            stages.insert(Stage::Describe);
            if caps.first_fetch {
                stages.insert(Stage::FirstFetch);
            }
            if caps.later_fetch {
                stages.insert(Stage::LaterFetch);
            }
        }
        Outcome::Error { stage: Stage::Prepare, .. } => {
            stages.remove(&Stage::Execute);
        }
        Outcome::Error { stage: Stage::FirstFetch, .. } => {
            stages.insert(Stage::Describe);
            stages.insert(Stage::FirstFetch);
        }
        Outcome::Error { stage: Stage::LaterFetch, .. } => {
            stages.extend([Stage::Describe, Stage::FirstFetch, Stage::LaterFetch]);
        }
        _ => {}
    }
    if obs.commit.is_some() {
        stages.insert(Stage::Commit);
    }
    stages
}

/// Run one group over every target. Reference targets run first.
pub async fn run_group(
    targets: &mut [Box<dyn Target>],
    group: &Group,
    cases: &[&Case],
    profile: &Profile,
) -> Result<Vec<CaseReport>, String> {
    let dialect = profile.dialect;
    let seed: Vec<String> = baseline(dialect)
        .iter()
        .map(|s| s.to_string())
        .chain(group.fixtures.iter().cloned())
        .collect();
    // A fixture that one target cannot load fails that target's cases of this
    // group; the other groups and targets still run.
    let mut unseeded = Vec::new();
    for target in targets.iter_mut() {
        let failure = match target.prepare_group(&group.name, &seed).await {
            Ok(()) => None,
            // A fixture the reference rejects is a defect of the corpus.
            Err(e) if target.is_reference() => {
                return Err(format!("{} {}: {e}", target.name(), group.name));
            }
            Err(e) => Some(e),
        };
        unseeded.push(failure);
    }
    let mut reports = Vec::new();
    let mut dirty = false;
    for case in cases {
        let mut report = CaseReport { id: format!("{}::{}", group.name, case.name), ..Default::default() };
        let mut first: Option<(String, bool, Observation)> = None;
        for (target, unseeded) in targets.iter_mut().zip(&unseeded) {
            let name = target.name().to_string();
            if let Some(e) = unseeded {
                report.skipped.push((name.clone(), format!("fixture failed: {e}")));
                report.failures.push(Failure::new(
                    &name,
                    Mismatch::new(Stage::Setup, "fixture-failed", format!("fixture failed: {e}"), format!("fixture:{}", group.name)),
                ));
                report.observed.insert((name, Stage::Setup));
                continue;
            }
            let reference = target.is_reference();
            let seen = async {
                let rollback = observe_target(target.as_mut(), group, case, dialect, Close::Rollback, dirty).await?;
                let commit = if case.mutates() {
                    Some(observe_target(target.as_mut(), group, case, dialect, Close::Commit, true).await?)
                } else {
                    None
                };
                Ok::<_, String>(Observation { rollback, commit })
            }
            .await;
            let seen = match seen {
                Ok(v) => v,
                Err(e) => {
                    report.skipped.push((name.clone(), e.clone()));
                    report.failures.push(Failure::new(
                        &name,
                        Mismatch::new(Stage::Setup, "target-skipped", format!("target did not run the case: {e}"), "env".to_string()),
                    ));
                    report.observed.insert((name, Stage::Setup));
                    continue;
                }
            };
            report.executed.insert(name.clone());
            for s in observed_stages(&seen) {
                report.observed.insert((name.clone(), s));
            }
            let mut found = own_checks(&seen);
            let mut used = BTreeSet::new();
            match &first {
                // Without a reference the authored golden judges every
                // target; TrixDB is never the source of a golden.
                Some((_, true, want)) => found.extend(diff(case, dialect, want, &seen, true, &mut used)),
                Some((from, false, want)) => {
                    found.extend(check_expectation(case, &seen.rollback, dialect));
                    found.extend(diff(case, dialect, want, &seen, false, &mut used).into_iter().map(|mut m| {
                        m.detail = format!("vs {from}: {}", m.detail);
                        m
                    }));
                }
                None if reference => found.extend(check_expectation(case, &seen.rollback, dialect).into_iter().map(|mut m| {
                    m.detail = format!("corpus disagrees with the reference: {}", m.detail);
                    m
                })),
                None => found.extend(check_expectation(case, &seen.rollback, dialect)),
            }
            for conv in used {
                *report.conversions.entry(conv).or_default() += 1;
            }
            let mut seen_keys = BTreeSet::new();
            found.retain(|m| seen_keys.insert((m.stage, m.signature())));
            for m in found {
                report.observed.insert((name.clone(), m.stage));
                report.failures.push(Failure::new(&name, m));
            }
            if first.is_none() {
                first = Some((name, reference, seen));
            }
        }
        dirty = case.mutates();
        reports.push(report);
    }
    Ok(reports)
}

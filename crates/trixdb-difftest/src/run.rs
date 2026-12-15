//! Execute one case on one target and judge the observations.

use std::collections::{BTreeMap, BTreeSet};

use crate::case::{Case, Expect, Group, Step};
use crate::target::{Conn, Env, Outcome, Target};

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
#[allow(non_snake_case)]
pub fn BASELINE() -> &'static [&'static str] {
    if crate::target::is_mysql() {
        BASELINE_MYSQL
    } else {
        BASELINE_ORACLE
    }
}

fn error_label(code: u32) -> String {
    if crate::target::is_mysql() {
        format!("ERR-{code}")
    } else {
        format!("ORA-{code:05}")
    }
}

type State = BTreeMap<String, Outcome>;

#[derive(Debug)]
pub struct Observation {
    pub setup_error: Option<String>,
    pub outcome: Outcome,
    pub verify: Option<Outcome>,
    /// Tables as the case session sees them (uncommitted effects included).
    pub own: State,
    /// Tables as an independent session sees them.
    pub committed: State,
    pub reuse: Outcome,
}

fn tables(group: &Group, case: &Case) -> BTreeSet<String> {
    let statements = group
        .fixtures
        .iter()
        .map(String::as_str)
        .chain(BASELINE().iter().copied())
        .chain(case.setup.iter().map(|s| match s {
            Step::Run(s) | Step::Tolerated(s) | Step::Concurrent(s) | Step::Hold(s) => s.as_str(),
        }))
        .chain([case.sql.as_str()]);
    let mut names = BTreeSet::new();
    for sql in statements {
        let words: Vec<&str> = sql.split_whitespace().collect();
        for (i, w) in words.iter().enumerate() {
            if w.eq_ignore_ascii_case("TABLE")
                && words
                    .first()
                    .is_some_and(|f| f.eq_ignore_ascii_case("CREATE"))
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
            Outcome::Rows { columns, rows } => {
                columns.clear();
                rows.sort();
            }
            // Only the code is comparable across engines.
            Outcome::Error { message, .. } => message.clear(),
            _ => {}
        }
        state.insert(name.clone(), outcome);
    }
    state
}

pub async fn observe(
    env: &mut dyn Env,
    group: &Group,
    case: &Case,
) -> Result<(Observation, Option<State>), String> {
    let mut main = env.connect().await?;
    let mut other: Option<Box<dyn Conn>> = None;
    // Sessions that hold uncommitted locks until the case is over.
    let mut holders: Vec<Box<dyn Conn>> = Vec::new();
    let mut setup_error = None;
    for step in &case.setup {
        match step {
            Step::Run(sql) => {
                if let Outcome::Error { message, .. } = main.run(sql, &[]).await {
                    setup_error.get_or_insert(format!("setup `{sql}`: {message}"));
                }
            }
            Step::Tolerated(sql) => {
                main.run(sql, &[]).await;
            }
            Step::Hold(sql) => {
                let mut conn = env.connect().await?;
                if let Outcome::Error { message, .. } = conn.run(sql, &[]).await {
                    setup_error.get_or_insert(format!("hold `{sql}`: {message}"));
                }
                holders.push(conn);
            }
            Step::Concurrent(sql) => {
                let mut conn = env.connect().await?;
                if let Outcome::Error { message, .. } = conn.run(sql, &[]).await {
                    setup_error.get_or_insert(format!("concurrent `{sql}`: {message}"));
                }
                conn.run("COMMIT", &[]).await;
                other = Some(conn);
            }
        }
    }
    let outcome = main.run(&case.sql, &case.binds).await;
    let reuse = main.run("SELECT 1 FROM dual", &[]).await;
    let (mut verify, mut own, mut committed) = (None, State::new(), State::new());
    let mutates = case.mutates();
    let names = tables(group, case);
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
        committed = snapshot(other.as_mut(), &names).await;
    }
    main.run("ROLLBACK", &[]).await;
    drop(main);
    drop(other);
    drop(holders);
    let durable = match mutates {
        true => match env.durable().await? {
            Some(mut conn) => Some(snapshot(conn.as_mut(), &names).await),
            None => None,
        },
        false => None,
    };
    Ok((
        Observation {
            setup_error,
            outcome,
            verify,
            own,
            committed,
            reuse,
        },
        durable,
    ))
}

fn sorted(rows: &[String]) -> Vec<String> {
    let mut rows = rows.to_vec();
    rows.sort();
    rows
}

fn show(rows: &[String]) -> String {
    let mut text = rows
        .iter()
        .take(8)
        .map(|r| format!("\n        {r}"))
        .collect::<String>();
    if rows.len() > 8 {
        text.push_str(&format!("\n        … {} rows in all", rows.len()));
    }
    if rows.is_empty() {
        text.push_str(" (no rows)");
    }
    text
}

fn describe(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Rows { rows, .. } => format!("rows:{}", show(rows)),
        Outcome::Affected(n) => format!("{n} rows affected"),
        Outcome::Done => "success".into(),
        Outcome::Error {
            code,
            message,
            phase,
        } => format!("{} at {phase:?}: {message}", error_label(*code)),
    }
}

/// The authored expectation, checked when the case has one.
pub fn check_expectation(case: &Case, seen: &Observation) -> Vec<String> {
    let mut out = Vec::new();
    let got = &seen.outcome;
    let fail = |want: String| vec![format!("expected {want}; got {}", describe(got))];
    let ordered = case.is_ordered();
    match (&case.expect, got) {
        (Expect::Differential, _) => {}
        (Expect::Ok, Outcome::Error { .. }) => out = fail("success".into()),
        (Expect::Ok, _) => {}
        (Expect::Rows(want), Outcome::Rows { rows, .. }) => {
            let same = if ordered {
                want == rows
            } else {
                sorted(want) == sorted(rows)
            };
            if !same {
                out = fail(format!("rows:{}", show(want)));
            }
        }
        (Expect::Rows(want), _) => out = fail(format!("rows:{}", show(want))),
        (Expect::RowRegex(pattern), Outcome::Rows { rows, .. }) => {
            match regex::Regex::new(pattern) {
                Ok(re) if re.is_match(&rows.join("\n")) => {}
                _ => out = fail(format!("a row matching `{pattern}`")),
            }
        }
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
                .and_then(|d| d.parse::<u32>().ok()) {
                Some(want) => want == *code,
                None => message
                    .to_ascii_lowercase()
                    .contains(&token.to_ascii_lowercase()),
            };
            if !matched {
                out = fail(format!("error {token}"));
            }
        }
        (Expect::Error(token), _) => out = fail(format!("error {token}")),
    }
    if let (Some((_, want)), Some(got)) = (&case.verify, &seen.verify) {
        match got {
            Outcome::Rows { rows, .. } if rows.first() == Some(want) => {}
            _ => out.push(format!("verify expected {want}; got {}", describe(got))),
        }
    }
    out
}

/// Targets run one after another, so a stored SYSDATE differs between them.
/// Datetimes within an hour of the current time compare as one value.
fn unclock(seen: &Observation) -> Observation {
    let pattern = regex::Regex::new(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}(\.\d+)?")
        .expect("constant pattern");
    let now = chrono::Utc::now().naive_utc();
    let cell = |text: &str| {
        pattern
            .replace_all(text, |found: &regex::Captures<'_>| {
                let parsed =
                    chrono::NaiveDateTime::parse_from_str(&found[0], "%Y-%m-%d %H:%M:%S%.f");
                match parsed {
                    Ok(at) if (now - at).num_minutes().abs() < 60 => "<now>".to_string(),
                    _ => found[0].to_string(),
                }
            })
            .into_owned()
    };
    let outcome = |o: &Outcome| match o {
        Outcome::Rows { columns, rows } => Outcome::Rows {
            columns: columns.clone(),
            rows: rows.iter().map(|row| cell(row)).collect(),
        },
        other => other.clone(),
    };
    let state = |s: &State| s.iter().map(|(k, v)| (k.clone(), outcome(v))).collect();
    Observation {
        setup_error: seen.setup_error.clone(),
        outcome: outcome(&seen.outcome),
        verify: seen.verify.as_ref().map(outcome),
        own: state(&seen.own),
        committed: state(&seen.committed),
        reuse: seen.reuse.clone(),
    }
}

/// Every observable difference between a target and the one it must match.
/// `strict` adds column metadata and failure phase, which need a reference
/// that renders them the same way.
pub fn diff(case: &Case, want: &Observation, got: &Observation, strict: bool) -> Vec<String> {
    let mut out = Vec::new();
    let (want, got) = (&unclock(want), &unclock(got));
    let ordered = case.is_ordered();
    match (&want.outcome, &got.outcome) {
        (
            Outcome::Rows {
                columns: wc,
                rows: wr,
            },
            Outcome::Rows {
                columns: gc,
                rows: gr,
            },
        ) => {
            let same = if ordered {
                wr == gr
            } else {
                sorted(wr) == sorted(gr)
            };
            if !same {
                out.push(format!("rows differ: want{}\n      got{}", show(wr), show(gr)));
            }
            if wc != gc {
                out.push(format!("columns differ: want {wc:?} got {gc:?}"));
            }
        }
        (
            Outcome::Error {
                code: wc,
                phase: wp,
                ..
            },
            Outcome::Error {
                code: gc,
                phase: gp,
                ..
            },
        ) => {
            if wc != gc {
                out.push(format!(
                    "error code differs: want {} got {}",
                    error_label(*wc),
                    error_label(*gc)
                ));
            }
            if strict && wp != gp {
                out.push(format!("failure phase differs: want {wp:?} got {gp:?}"));
            }
        }
        (w, g) if w == g => {}
        (w, g) => out.push(format!(
            "outcome differs: want {}\n      got {}",
            describe(w),
            describe(g)
        )),
    }
    for (label, w, g) in [
        ("uncommitted", &want.own, &got.own),
        ("committed", &want.committed, &got.committed),
    ] {
        for (table, state) in w {
            if g.get(table) != Some(state) {
                out.push(format!(
                    "{label} state of {table} differs: want {} got {}",
                    describe(state),
                    g.get(table).map_or("nothing".into(), describe)
                ));
            }
        }
    }
    out
}

pub struct CaseReport {
    pub id: String,
    pub failures: Vec<String>,
}

/// Run one group over every target. Reference targets run first.
pub async fn run_group(
    targets: &mut [Box<dyn Target>],
    group: &Group,
    cases: &[&Case],
) -> Result<Vec<CaseReport>, String> {
    let seed: Vec<String> = BASELINE()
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
            Err(e) => Some(format!("[{}] fixture failed: {e}", target.name())),
        };
        unseeded.push(failure);
    }
    let mut reports = Vec::new();
    let mut dirty = false;
    for case in cases {
        let mut failures = Vec::new();
        let mut first: Option<(String, bool, Observation)> = None;
        for (target, unseeded) in targets.iter_mut().zip(&unseeded) {
            if let Some(failure) = unseeded {
                failures.push(failure.clone());
                continue;
            }
            let name = target.name().to_string();
            let reference = target.is_reference();
            let observed = async {
                let mut env = target.env(dirty).await?;
                let observed = observe(env.as_mut(), group, case).await;
                env.close().await;
                observed
            }
            .await;
            let (seen, durable) = match observed {
                Ok(v) => v,
                Err(e) => {
                    failures.push(format!("[{name}] {e}"));
                    continue;
                }
            };
            let mut own = Vec::new();
            if let Some(e) = &seen.setup_error {
                own.push(e.clone());
            }
            if !matches!(&seen.reuse, Outcome::Rows { rows, .. } if rows.as_slice() == ["1"]) {
                own.push(format!("session not reusable: {}", describe(&seen.reuse)));
            }
            if let Some(durable) = durable
                && durable != seen.committed
            {
                own.push("committed state changed after reopen/fork".into());
            }
            match &first {
                // Without a reference the authored golden judges every
                // target; TrixDB is never the source of a golden.
                Some((_, true, want)) => own.extend(diff(case, want, &seen, true)),
                Some((from, false, want)) => {
                    own.extend(check_expectation(case, &seen));
                    own.extend(
                        diff(case, want, &seen, false)
                            .into_iter()
                            .map(|d| format!("vs {from}: {d}")),
                    );
                }
                None if reference => own.extend(
                    check_expectation(case, &seen)
                        .into_iter()
                        .map(|d| format!("corpus disagrees with Oracle: {d}")),
                ),
                None => own.extend(check_expectation(case, &seen)),
            }
            failures.extend(own.into_iter().map(|f| format!("[{name}] {f}")));
            if first.is_none() {
                first = Some((name, reference, seen));
            }
        }
        dirty = case.mutates();
        reports.push(CaseReport {
            id: format!("{}::{}", group.name, case.name),
            failures,
        });
    }
    Ok(reports)
}

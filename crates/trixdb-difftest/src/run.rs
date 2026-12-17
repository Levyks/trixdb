//! Execute one case on one target and judge the typed observations.
//!
//! Each target is observed in up to two passes on fresh environments: a
//! rollback pass (the statement, reuse, own and independent views, rollback,
//! reopen) and, for cases that can change state, a commit pass (commit,
//! published view, reopen). Judging is typed: see `compare.rs`.

#[allow(unused_imports)]
use std::collections::{BTreeMap, BTreeSet};

use crate::case::{Case, ClockRef, Expect, Group, Step};
use crate::compare::*;
use crate::observe::*;
use crate::render::{legacy_row_matches, render_row};
use crate::target::{Conn, Env, Target};
use crate::variant::{self, CaseCtx, Claim, PathCounts, Verdict};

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
    if dialect.is_mysql() {
        BASELINE_MYSQL
    } else {
        BASELINE_ORACLE
    }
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
    /// Counters of the path the case's own statement took on the case session.
    pub paths: PathCounts,
    /// Index probes per captured view: every row found through each index
    /// must equal the base scan.
    pub probes: Vec<(&'static str, ProbeReport)>,
}

/// Index probes of one captured view.
#[derive(Clone, Debug, Default)]
pub struct ProbeReport {
    pub probes: usize,
    /// Keys not probed (NULL, float, temporal or collation-dependent text).
    pub skipped: usize,
    pub errors: Vec<String>,
    /// Why index metadata could not be read, if so.
    pub unavailable: Option<String>,
    /// Index/point/covering scans the engine counted while probing, where the
    /// connection exposes counters.
    pub via_index: Option<u64>,
}

fn sql_literal(cell: &Cell, dialect: Dialect) -> Option<String> {
    match cell {
        Cell::Exact(d) => Some(d.plain()),
        // MySQL text comparison follows the column collation: the base-scan
        // side could not be reproduced locally.
        Cell::Text(t) if !dialect.is_mysql() && !t.is_empty() => {
            Some(format!("'{}'", t.replace('\'', "''")))
        }
        _ => None,
    }
}

fn same_key(a: &Cell, b: &Cell) -> bool {
    match (a, b) {
        (Cell::Exact(x), Cell::Exact(y)) => x.minimal() == y.minimal(),
        _ => a == b,
    }
}

/// Read each table's index columns from the dictionary, then look up every
/// distinct key (and each composite's leading column) through a predicate the
/// index can serve, and compare with the rows of the base scan.
async fn probe_indexes(conn: &mut dyn Conn, state: &State, dialect: Dialect) -> ProbeReport {
    let mut report = ProbeReport::default();
    let counters = |c: &mut dyn Conn| c.paths();
    let before = counters(conn);
    for (table, scanned) in state {
        let Outcome::Rows { columns, rows } = scanned else {
            continue;
        };
        let bare = table.trim_matches(|c| c == '"' || c == '`');
        let quoted = table.starts_with('"') || table.starts_with('`');
        let meta = if dialect.is_mysql() {
            format!(
                "SELECT index_name, column_name, seq_in_index FROM information_schema.statistics \
                 WHERE table_schema = DATABASE() AND table_name = '{}' ORDER BY index_name, seq_in_index",
                bare.replace('\'', "''")
            )
        } else {
            format!(
                "SELECT index_name, column_name, column_position FROM user_ind_columns \
                 WHERE table_name = '{}' ORDER BY index_name, column_position",
                (if quoted {
                    bare.to_string()
                } else {
                    bare.to_ascii_uppercase()
                })
                .replace('\'', "''")
            )
        };
        let listed = match conn.run(&meta, &[]).await {
            Outcome::Rows { rows, .. } => rows,
            other => {
                report.unavailable = Some(format!(
                    "index metadata of {table}: {}",
                    describe(&other, |c| format!("code {c}"))
                ));
                continue;
            }
        };
        let mut indexes: Vec<(String, Vec<String>)> = Vec::new();
        for row in &listed {
            let (Some(Cell::Text(index)), Some(Cell::Text(column))) = (row.first(), row.get(1))
            else {
                continue;
            };
            match indexes.iter_mut().find(|(i, _)| i == index) {
                Some((_, cols)) => cols.push(column.clone()),
                None => indexes.push((index.clone(), vec![column.clone()])),
            }
        }
        let position = |name: &str| {
            columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(name))
        };
        for (index, cols) in indexes.iter().take(8) {
            let Some(at): Option<Vec<usize>> = cols.iter().map(|c| position(c)).collect() else {
                // Oracle materializes a function-based index key as a hidden
                // SYS_NC...$ column. It is part of the index metadata, not of
                // the table's SELECT * projection; probing it would require
                // re-evaluating the indexed expression, which this metadata
                // alone does not carry.
                if cols.iter().any(|c| {
                    let upper = c.to_ascii_uppercase();
                    upper.starts_with("SYS_NC") && upper.ends_with('$')
                }) {
                    report.skipped += 1;
                } else {
                    report.errors.push(format!(
                        "{table}.{index}: index column not in the table's result"
                    ));
                }
                continue;
            };
            // The whole key, and the leading column of a composite.
            let mut prefixes = vec![at.len()];
            if at.len() > 1 {
                prefixes.insert(0, 1);
            }
            for take in prefixes {
                let (keys, names) = (&at[..take], &cols[..take]);
                let mut seen: Vec<Vec<&Cell>> = Vec::new();
                for row in rows {
                    let key: Vec<&Cell> = keys.iter().map(|k| &row[*k]).collect();
                    if seen
                        .iter()
                        .any(|s| s.iter().zip(&key).all(|(a, b)| same_key(a, b)))
                    {
                        continue;
                    }
                    let literals: Option<Vec<String>> =
                        key.iter().map(|c| sql_literal(c, dialect)).collect();
                    let Some(literals) = literals else {
                        report.skipped += 1;
                        continue;
                    };
                    seen.push(key.clone());
                    if seen.len() > 20 {
                        break;
                    }
                    let quote = |c: &str| {
                        if dialect.is_mysql() {
                            format!("`{c}`")
                        } else {
                            format!("\"{c}\"")
                        }
                    };
                    let predicate: Vec<String> = names
                        .iter()
                        .zip(&literals)
                        .map(|(c, l)| format!("{} = {l}", quote(c)))
                        .collect();
                    let from = if dialect.is_mysql() {
                        table.clone()
                    } else {
                        format!("\"CORPUS\".{table}")
                    };
                    let sql = format!("SELECT * FROM {from} WHERE {}", predicate.join(" AND "));
                    let mut found = conn.run(&sql, &[]).await;
                    report.probes += 1;
                    let Outcome::Rows { rows: via, .. } = &mut found else {
                        report.errors.push(format!(
                            "{table}.{index}: `{sql}` -> {}",
                            describe(&found, |c| format!("code {c}"))
                        ));
                        continue;
                    };
                    via.sort();
                    let mut expected: Vec<&Vec<Cell>> = rows
                        .iter()
                        .filter(|r| keys.iter().zip(&key).all(|(k, c)| same_key(&r[*k], c)))
                        .collect();
                    expected.sort();
                    if via.iter().collect::<Vec<_>>() != expected {
                        report.errors.push(format!(
                            "{table}.{index} key ({}): the index lookup found {} row(s), the base scan {}",
                            literals.join(", "),
                            via.len(),
                            expected.len()
                        ));
                    }
                }
            }
        }
    }
    let after = counters(conn);
    if !before.0.is_empty() || !after.0.is_empty() {
        let idx = |c: &PathCounts| {
            c.sum(&[
                variant::POINT_SCANS,
                variant::INDEX_SCANS,
                variant::COVERING_SCANS,
            ])
        };
        report.via_index = Some(idx(&after).saturating_sub(idx(&before)));
    }
    report
}

/// A target's observation of a case: the rollback pass, plus the commit pass
/// for cases that can change state.
#[derive(Debug)]
pub struct Observation {
    pub rollback: Observed,
    pub commit: Option<Observed>,
}

/// Tables a case can leave state in: every `CREATE TABLE` of the fixtures,
/// baseline, setup and the statement itself, named as the snapshot must
/// select them (unquoted names fold to lower case, quoted ones keep their
/// quotes and spelling).
pub fn tables(group: &Group, case: &Case, dialect: Dialect) -> BTreeSet<String> {
    use std::sync::OnceLock;
    static CREATE: OnceLock<regex::Regex> = OnceLock::new();
    let create = CREATE.get_or_init(|| {
        regex::Regex::new(
            r#"(?is)\bCREATE\s+(?:OR\s+REPLACE\s+)?(?:GLOBAL\s+TEMPORARY\s+|TEMPORARY\s+)?TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?("(?:[^"]|"")+"|`(?:[^`]|``)+`|[\w$#.]+)"#,
        )
        .expect("static pattern")
    });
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
        if let Some(found) = create.captures(sql).and_then(|c| c.get(1)) {
            let name = found.as_str();
            let quoted = name.starts_with('"') || name.starts_with('`');
            names.insert(if quoted {
                name.to_string()
            } else {
                name.to_ascii_lowercase()
            });
        }
    }
    names
}

/// Whether the case removes or renames tables, so that a table's snapshot
/// may legitimately fail (and equally on both sides).
pub fn removes_tables(case: &Case) -> bool {
    let steps = case.setup.iter().map(|s| match s {
        Step::Run(s) | Step::Tolerated(s) | Step::Concurrent(s) | Step::Hold(s) => s.as_str(),
    });
    steps.chain([case.sql.as_str()]).any(|sql| {
        let upper = sql.to_ascii_uppercase();
        upper.contains("DROP")
            || upper.contains("RENAME")
            || upper.contains("FLASHBACK")
            || upper.contains("TRUNCATE")
            || upper.contains("CREATE TEMPORARY TABLE")
            || upper.contains("LOCK TABLES")
    })
}

async fn snapshot(conn: &mut dyn Conn, names: &BTreeSet<String>, dialect: Dialect) -> State {
    let mut state = State::new();
    for name in names {
        // Oracle tables are owned by CORPUS even after a case changes its
        // CURRENT_SCHEMA; qualify the probe so state verification does not
        // depend on unqualified name resolution.
        let table = if dialect.is_mysql() {
            if name.contains('.') {
                name.clone()
            } else {
                format!("corpus.{name}")
            }
        } else {
            format!("\"CORPUS\".{name}")
        };
        let mut outcome = conn.run(&format!("SELECT * FROM {table}"), &[]).await;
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
        Outcome::Error {
            code,
            message,
            rows_before,
            ..
        } => Outcome::Error {
            code,
            message,
            stage,
            rows_before,
        },
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Clock relations
// ---------------------------------------------------------------------------

/// How far a clock-valued field may be from the observer's clock: the targets
/// run one after another within seconds, so minutes is already generous.
pub const CLOCK_TOLERANCE_MINUTES: i64 = 5;

fn clock_kind(cell: &Cell) -> Option<ClockKind> {
    match cell {
        Cell::Date(_) => Some(ClockKind::Date),
        Cell::Timestamp(t) if t.offset_minutes.is_some() => Some(ClockKind::TimestampTz),
        Cell::Timestamp(_) => Some(ClockKind::Timestamp),
        _ => None,
    }
}

fn clock_ok(cell: &Cell, now: chrono::NaiveDateTime) -> bool {
    let (d, offset) = match cell {
        Cell::Date(d) => (*d, 0i64),
        Cell::Timestamp(t) => (t.date, i64::from(t.offset_minutes.unwrap_or(0))),
        _ => return false,
    };
    let at = chrono::NaiveDate::from_ymd_opt(d.year, u32::from(d.month), u32::from(d.day))
        .and_then(|date| {
            date.and_hms_opt(u32::from(d.hour), u32::from(d.minute), u32::from(d.second))
        });
    // The local reading minus its offset is the UTC instant.
    at.is_some_and(|at| {
        (now - (at - chrono::Duration::minutes(offset)))
            .num_minutes()
            .abs()
            < CLOCK_TOLERANCE_MINUTES
    })
}

/// Check one declared clock column of a row set: every value must be a
/// datetime within minutes of the observer's clock. Checked cells become
/// [`Cell::ClockChecked`] keeping their kind; nothing else is touched. A
/// directive that names a result, column or outcome that is not there is an
/// error, never a silent pass.
fn check_clock(
    outcome: &mut Outcome,
    column: ColumnRef<'_>,
    now: chrono::NaiveDateTime,
    label: &str,
    errors: &mut Vec<String>,
) {
    let Outcome::Rows { columns, rows } = outcome else {
        errors.push(format!(
            "{label}: clock directive but the outcome has no rows ({})",
            describe(outcome, |c| format!("code {c}"))
        ));
        return;
    };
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
            errors.push(format!("{label}: row {n} value {} is not within {CLOCK_TOLERANCE_MINUTES} minutes of the clock", row[i]));
        }
        match clock_kind(&row[i]) {
            Some(kind) => row[i] = Cell::ClockChecked(kind),
            None => {
                errors.push(format!(
                    "{label}: row {n} value {} is not a date or timestamp",
                    row[i]
                ));
            }
        }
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
            ClockRef::Result(i) => check_clock(
                &mut obs.outcome,
                ColumnRef::Index(*i),
                now,
                "result",
                &mut errors,
            ),
            ClockRef::Stored { table, column } => {
                let views = [
                    ("own", Some(&mut obs.own)),
                    ("independent", Some(&mut obs.independent)),
                    ("after-close", Some(&mut obs.after_close)),
                    ("reopened", obs.reopened.as_mut()),
                ];
                for (view, state) in views {
                    // A view that was captured must hold the named table.
                    let Some(state) = state.filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    match state.get_mut(table) {
                        Some(o) => check_clock(
                            o,
                            ColumnRef::Name(column),
                            now,
                            &format!("{view} {table}.{column}"),
                            &mut errors,
                        ),
                        None => errors.push(format!(
                            "{view}: clock directive names table {table}, which was not captured"
                        )),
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
                if let Outcome::Error { message, .. } | Outcome::Fault { message, .. } =
                    main.run(sql, &[]).await
                {
                    setup_error.get_or_insert((sql.clone(), message));
                }
            }
            Step::Tolerated(sql) => {
                main.run(sql, &[]).await;
            }
            Step::Hold(sql) => {
                let mut conn = env.connect().await?;
                // A MySQL session commits each statement, which would release
                // the locks the step exists to hold.
                if dialect.is_mysql() {
                    conn.run("SET autocommit = 0", &[]).await;
                }
                if let Outcome::Error { message, .. } | Outcome::Fault { message, .. } =
                    conn.run(sql, &[]).await
                {
                    setup_error.get_or_insert((sql.clone(), message));
                }
                holders.push(conn);
            }
            Step::Concurrent(sql) => {
                let mut conn = env.connect().await?;
                if let Outcome::Error { message, .. } | Outcome::Fault { message, .. } =
                    conn.run(sql, &[]).await
                {
                    setup_error.get_or_insert((sql.clone(), message));
                }
                conn.run("COMMIT", &[]).await;
                other = Some(conn);
            }
        }
    }
    main.reset_paths();
    let outcome = main.run(&case.sql, &case.binds).await;
    let paths = main.paths();
    let reuse = main
        .run(
            if dialect.is_mysql() {
                "SELECT 1"
            } else {
                "SELECT 1 FROM dual"
            },
            &[],
        )
        .await;
    let names = tables(group, case, dialect);
    let mutates = case.mutates();
    let (mut verify, mut own, mut independent, mut after_close) =
        (None, State::new(), State::new(), State::new());
    let mut probes: Vec<(&'static str, ProbeReport)> = Vec::new();
    let closing;
    match close {
        Close::Rollback => {
            if mutates {
                own = snapshot(main.as_mut(), &names, dialect).await;
                probes.push(("own", probe_indexes(main.as_mut(), &own, dialect).await));
                if other.is_none() {
                    other = Some(env.connect().await?);
                }
                let other = other.as_mut().ok_or("no verify session")?;
                other.run("ROLLBACK", &[]).await;
                if let Some((sql, _)) = &case.verify {
                    verify = Some(other.run(sql, &[]).await);
                }
                independent = snapshot(other.as_mut(), &names, dialect).await;
            }
            closing = as_stage(main.run("ROLLBACK", &[]).await, Stage::Rollback);
            if mutates {
                // A fresh session, not the case session: the case may have
                // changed its own context (current schema, time zone).
                let mut fresh = env.connect().await?;
                fresh.run("ROLLBACK", &[]).await;
                after_close = snapshot(fresh.as_mut(), &names, dialect).await;
                probes.push((
                    "after-rollback",
                    probe_indexes(fresh.as_mut(), &after_close, dialect).await,
                ));
            }
        }
        Close::Commit => {
            own = snapshot(main.as_mut(), &names, dialect).await;
            closing = as_stage(main.run("COMMIT", &[]).await, Stage::Commit);
            let mut fresh = env.connect().await?;
            fresh.run("ROLLBACK", &[]).await;
            after_close = snapshot(fresh.as_mut(), &names, dialect).await;
            probes.push((
                "published",
                probe_indexes(fresh.as_mut(), &after_close, dialect).await,
            ));
        }
    }
    drop(main);
    drop(other);
    drop(holders);
    let reopened = match mutates {
        true => match env.durable().await? {
            Some(mut conn) => {
                let state = snapshot(conn.as_mut(), &names, dialect).await;
                probes.push((
                    "reopened",
                    probe_indexes(conn.as_mut(), &state, dialect).await,
                ));
                Some(state)
            }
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
        paths,
        probes,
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
    rows.iter()
        .map(|r| render_row(r, &families, dialect))
        .collect()
}

fn show(rows: &[String]) -> String {
    let mut text: String = rows
        .iter()
        .take(8)
        .map(|r| format!("\n        {r}"))
        .collect();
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
    // A harness fault is reported by `own_checks`; a golden never matches it.
    if got.is_fault() {
        return Vec::new();
    }
    // A failure stays at the stage the target reported; a wrong result is
    // attributed to where the target delivers rows.
    let stage = match got {
        Outcome::Error { stage, .. } => *stage,
        _ => delivery_stage(&seen.caps),
    };
    let ordered = case.is_ordered();
    let typed = |o: &Outcome| match o {
        Outcome::Rows { rows, .. } => rows
            .iter()
            .map(|r| show_row(r))
            .collect::<Vec<_>>()
            .join("\n"),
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
                    rows.iter()
                        .zip(want)
                        .all(|(r, w)| legacy_row_matches(r, &families, dialect, w))
                } else {
                    let mut spare: Vec<&Vec<Cell>> = rows.iter().collect();
                    want.iter().all(|w| {
                        match spare
                            .iter()
                            .position(|r| legacy_row_matches(r, &families, dialect, w))
                        {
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
        (Expect::RowRegex(pattern), Outcome::Rows { columns, rows }) => {
            match regex::Regex::new(pattern) {
                Ok(re) if re.is_match(&lines(columns, rows, dialect).join("\n")) => {}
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
                .and_then(|d| d.parse::<u32>().ok())
            {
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
        let ok = match got {
            Outcome::Rows { columns, rows } => {
                let families: Vec<Family> = columns.iter().map(|c| c.family).collect();
                rows.first()
                    .is_some_and(|r| legacy_row_matches(r, &families, dialect, want))
            }
            _ => false,
        };
        if !ok {
            out.push(Mismatch::new(
                Stage::Execute,
                "verify-differs",
                format!(
                    "verify expected {want}; got {}",
                    describe_legacy(got, dialect)
                ),
                match got {
                    Outcome::Rows { rows, .. } => {
                        rows.first().map(|r| show_row(r)).unwrap_or_default()
                    }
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
        Outcome::Results { sets, .. } => format!("{} result sets", sets.len()),
        Outcome::Done => "done".into(),
        Outcome::Fault { stage, .. } => format!("fault({})", stage.label()),
    }
}

/// Self-consistency checks that need no reference.
fn own_checks(seen: &Observation, case: &Case) -> Vec<Mismatch> {
    let mut out = Vec::new();
    let removes = removes_tables(case);
    let failed_create = |table: &str, pass: &Observed| -> bool {
        let name_matches = |sql: &str| -> bool {
            let upper = sql.to_ascii_uppercase();
            let Some(at) = upper.find("CREATE TABLE") else {
                return false;
            };
            let rest = sql[at + "CREATE TABLE".len()..].trim_start();
            let lower = rest.to_ascii_lowercase();
            let rest = if lower.starts_with("if not exists") {
                rest["if not exists".len()..].trim_start()
            } else {
                rest
            };
            let rest = rest.trim_start_matches(['`', '"']);
            let ident: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
                .collect();
            let table_ident = table.trim_matches(['`', '"']).to_ascii_lowercase();
            !ident.is_empty() && ident == table_ident
        };
        pass.setup_error.as_ref().is_some_and(|(sql, _)| name_matches(sql))
            || (matches!(pass.outcome, Outcome::Error { .. } | Outcome::Fault { .. })
                && name_matches(&case.sql))
    };
    for pass in std::iter::once(&seen.rollback).chain(seen.commit.as_ref()) {
        // Faults of the harness or its drivers, wherever they surfaced.
        let states: [(&str, Option<&State>); 4] = [
            ("own", Some(&pass.own)),
            ("independent", Some(&pass.independent)),
            ("after-close", Some(&pass.after_close)),
            ("reopened", pass.reopened.as_ref()),
        ];
        let mut named: Vec<(String, &Outcome)> = vec![
            ("statement".into(), &pass.outcome),
            ("reuse".into(), &pass.reuse),
            ("close".into(), &pass.closing),
        ];
        named.extend(pass.verify.as_ref().map(|v| ("verify".to_string(), v)));
        for (view, state) in states {
            for (table, outcome) in state.into_iter().flatten() {
                named.push((format!("{view} {table}"), outcome));
            }
        }
        for (what, outcome) in &named {
            if let Outcome::Fault { stage, message } = outcome {
                out.push(Mismatch::new(
                    *stage,
                    HARNESS_FAULT,
                    format!("harness fault in {what} at {}: {message}", stage.label()),
                    format!("{what}:{message}"),
                ));
            }
            // A failed snapshot is a difference unless the case removed tables
            // or a failed CREATE TABLE explains the absent table.
            if let Outcome::Error { code, .. } = outcome
                && what.contains(' ')
                && !removes
                && !failed_create(what.split_once(' ').map_or("", |(_, table)| table), pass)
            {
                out.push(Mismatch::new(
                    Stage::Execute,
                    "state-error",
                    format!(
                        "snapshot `{what}` failed with code {code} though the case removes no table"
                    ),
                    format!("{what}:{code}"),
                ));
            }
        }
        if let (Some(keys), Outcome::Rows { columns, .. }) = (&case.order_keys, &pass.outcome)
            && let Some(bad) = keys.iter().find(|k| **k >= columns.len())
        {
            out.push(Mismatch::new(
                Stage::Describe,
                "bad-order-key",
                format!(
                    "-- order-keys names column {bad} but the result has {} column(s)",
                    columns.len()
                ),
                format!("{bad}/{}", columns.len()),
            ));
        }
        for (view, probe) in &pass.probes {
            for e in &probe.errors {
                out.push(Mismatch::new(
                    Stage::Execute,
                    "index-probe",
                    format!("index probe ({view}): {e}"),
                    format!("{view}:{e}"),
                ));
            }
        }
        if let Some((sql, message)) = &pass.setup_error {
            out.push(Mismatch::new(
                Stage::Setup,
                "setup-failed",
                format!("setup `{sql}`: {message}"),
                sql.clone(),
            ));
        }
        for e in &pass.relation_errors {
            out.push(Mismatch::new(
                Stage::Execute,
                "clock-relation",
                format!("clock relation: {e}"),
                e.clone(),
            ));
        }
        let usable = matches!(
            &pass.reuse,
            Outcome::Rows { rows, .. } if rows.len() == 1 && rows[0] == [Cell::Exact(Decimal::from_i64(1))]
        );
        if !usable {
            out.push(Mismatch::new(
                Stage::Reuse,
                "session-not-reusable",
                format!(
                    "session not reusable: {}",
                    describe(&pass.reuse, |c| format!("code {c}"))
                ),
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
                        "state after ROLLBACK differs from what an independent session saw"
                            .to_string(),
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
    let expected = removes_tables(case);
    let mut out = compare_outcomes(
        &case.order(),
        dialect,
        OutcomeSide {
            outcome: &want.rollback.outcome,
            caps: &want.rollback.caps,
        },
        OutcomeSide {
            outcome: &got.rollback.outcome,
            caps: &got.rollback.caps,
        },
        strict,
        used,
        &label,
    );
    let (w, g) = (&want.rollback, &got.rollback);
    out.extend(compare_outcomes(
        &Order::Ordered,
        dialect,
        OutcomeSide {
            outcome: &w.closing,
            caps: &w.caps,
        },
        OutcomeSide {
            outcome: &g.closing,
            caps: &g.caps,
        },
        false,
        used,
        &label,
    ));
    for (kind, stage, a, b) in [
        ("state-own", Stage::Execute, &w.own, &g.own),
        (
            "state-independent",
            Stage::Execute,
            &w.independent,
            &g.independent,
        ),
        (
            "state-after-rollback",
            Stage::Rollback,
            &w.after_close,
            &g.after_close,
        ),
    ] {
        out.extend(compare_state(
            kind, stage, dialect, a, b, expected, used, &label,
        ));
    }
    if let (Some(a), Some(b)) = (&w.reopened, &g.reopened) {
        out.extend(compare_state(
            "state-reopened",
            Stage::Rollback,
            dialect,
            a,
            b,
            expected,
            used,
            &label,
        ));
    }
    if let (Some(a), Some(b)) = (&w.verify, &g.verify) {
        out.extend(
            compare_outcomes(
                &Order::Ordered,
                dialect,
                OutcomeSide {
                    outcome: a,
                    caps: &w.caps,
                },
                OutcomeSide {
                    outcome: b,
                    caps: &g.caps,
                },
                false,
                used,
                &label,
            )
            .into_iter()
            .map(|mut m| {
                m.detail = format!("verify query: {}", m.detail);
                m.canon = format!("verify|{}", m.canon);
                m
            }),
        );
    }
    if let (Some(wc), Some(gc)) = (&want.commit, &got.commit) {
        out.extend(compare_outcomes(
            &Order::Ordered,
            dialect,
            OutcomeSide {
                outcome: &wc.closing,
                caps: &wc.caps,
            },
            OutcomeSide {
                outcome: &gc.closing,
                caps: &gc.caps,
            },
            false,
            used,
            &label,
        ));
        out.extend(compare_state(
            "state-published",
            Stage::Commit,
            dialect,
            &wc.after_close,
            &gc.after_close,
            expected,
            used,
            &label,
        ));
        if let (Some(a), Some(b)) = (&wc.reopened, &gc.reopened) {
            out.extend(compare_state(
                "state-reopened",
                Stage::Commit,
                dialect,
                a,
                b,
                expected,
                used,
                &label,
            ));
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
        Self {
            target: target.into(),
            stage: m.stage,
            signature: m.signature(),
            detail: m.detail.clone(),
        }
    }
    pub fn line(&self) -> String {
        format!(
            "[{}] {}: {}  <{}>",
            self.target,
            self.stage.label(),
            self.detail,
            self.signature
        )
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
    /// The case has no authored golden: only a reference or another target judges it.
    pub differential: bool,
    /// A reference target executed the case.
    pub reference_ran: bool,
    /// What the reference answered, one line per column, row or error.
    pub reference: Vec<String>,
    /// Variant claims judged for this case: `(target, claim, verdict)`.
    pub paths: Vec<(String, Claim, Verdict)>,
    /// Index probes: `(target, view, report)`.
    pub probes: Vec<(String, &'static str, ProbeReport)>,
}

/// An outcome as typed text, nothing rounded or trimmed.
fn transcript(outcome: &Outcome) -> Vec<String> {
    match outcome {
        Outcome::Results { sets, end } => sets
            .iter()
            .enumerate()
            .flat_map(|(at, set)| {
                std::iter::once(format!("result set {}", at + 1)).chain(transcript(set))
            })
            .chain(transcript(end))
            .collect(),
        Outcome::Rows { columns, rows } => columns
            .iter()
            .map(|column| {
                let number = |part: Option<i32>| part.map_or("-".to_string(), |n| n.to_string());
                format!(
                    "column {:?} {} {} {} {}",
                    column.name,
                    column.native,
                    number(column.precision),
                    number(column.scale),
                    match column.nullable {
                        Some(true) => "nullable",
                        Some(false) => "required",
                        None => "unknown",
                    }
                )
            })
            .chain(rows.iter().map(|row| {
                let cells: Vec<String> = row.iter().map(ToString::to_string).collect();
                format!("row {}", cells.join(" | "))
            }))
            .collect(),
        Outcome::Affected(count) => vec![format!("affected {count}")],
        Outcome::Done => vec!["done".to_string()],
        Outcome::Results { sets, end } => sets
            .iter()
            .chain(std::iter::once(&**end))
            .flat_map(transcript)
            .collect(),
        Outcome::Error {
            code,
            message,
            stage,
            ..
        } => vec![format!("error {code} at {}: {message}", stage.label())],
        Outcome::Fault { stage, message } => vec![format!("fault at {}: {message}", stage.label())],
    }
}

/// Stages a pass actually observed, given what its driver exposes.
fn observed_stages(obs: &Observation) -> BTreeSet<Stage> {
    let mut stages: BTreeSet<Stage> =
        [Stage::Setup, Stage::Execute, Stage::Reuse, Stage::Rollback].into();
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
        Outcome::Error {
            stage: Stage::Prepare,
            ..
        } => {
            stages.remove(&Stage::Execute);
        }
        Outcome::Error {
            stage: Stage::FirstFetch,
            ..
        } => {
            stages.insert(Stage::Describe);
            stages.insert(Stage::FirstFetch);
        }
        Outcome::Error {
            stage: Stage::LaterFetch,
            ..
        } => {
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
        let mut report = CaseReport {
            id: format!("{}::{}", group.name, case.name),
            differential: matches!(case.expect, Expect::Differential),
            ..Default::default()
        };
        let mut first: Option<(String, bool, Observation)> = None;
        for (target, unseeded) in targets.iter_mut().zip(&unseeded) {
            let name = target.name().to_string();
            if let Some(e) = unseeded {
                report
                    .skipped
                    .push((name.clone(), format!("fixture failed: {e}")));
                report.failures.push(Failure::new(
                    &name,
                    Mismatch::new(
                        Stage::Setup,
                        "fixture-failed",
                        format!("fixture failed: {e}"),
                        format!("fixture:{}", group.name),
                    ),
                ));
                report.observed.insert((name, Stage::Setup));
                continue;
            }
            let reference = target.is_reference();
            let seen = async {
                let rollback = observe_target(
                    target.as_mut(),
                    group,
                    case,
                    dialect,
                    Close::Rollback,
                    dirty,
                )
                .await?;
                let commit = if case.mutates() {
                    Some(
                        observe_target(target.as_mut(), group, case, dialect, Close::Commit, true)
                            .await?,
                    )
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
                        Mismatch::new(
                            Stage::Setup,
                            "target-skipped",
                            format!("target did not run the case: {e}"),
                            e.clone(),
                        ),
                    ));
                    report.observed.insert((name, Stage::Setup));
                    continue;
                }
            };
            report.executed.insert(name.clone());
            for s in observed_stages(&seen) {
                report.observed.insert((name.clone(), s));
            }
            let mut found = own_checks(&seen, case);
            let mut used = BTreeSet::new();
            report.reference_ran |= reference;
            if reference {
                report.reference = transcript(&seen.rollback.outcome);
            }
            for (view, probe) in &seen.rollback.probes {
                report.probes.push((name.clone(), view, probe.clone()));
            }
            if let Some(commit) = &seen.commit {
                for (view, probe) in &commit.probes {
                    report.probes.push((name.clone(), view, probe.clone()));
                }
            }
            let ctx = CaseCtx {
                query: case.is_query(),
                mutates: case.mutates(),
                rows: match &seen.rollback.outcome {
                    Outcome::Rows { rows, .. } => rows.len(),
                    _ => 0,
                },
                reopened: seen.rollback.reopened.is_some(),
            };
            for claim in target.claims() {
                let verdict = variant::evaluate(claim, &ctx, &seen.rollback.paths);
                if let Verdict::Violated(why) = &verdict {
                    found.push(Mismatch::new(
                        Stage::Execute,
                        "variant-path",
                        format!("variant claim {} violated: {why}", claim.label()),
                        claim.label(),
                    ));
                }
                report.paths.push((name.clone(), claim, verdict));
            }
            match &first {
                // Without a reference the authored golden judges every
                // target; TrixDB is never the source of a golden.
                Some((_, true, want)) => {
                    found.extend(diff(case, dialect, want, &seen, true, &mut used))
                }
                Some((from, false, want)) => {
                    found.extend(check_expectation(case, &seen.rollback, dialect));
                    found.extend(
                        diff(case, dialect, want, &seen, false, &mut used)
                            .into_iter()
                            .map(|mut m| {
                                m.detail = format!("vs {from}: {}", m.detail);
                                m
                            }),
                    );
                }
                None if reference => found.extend(
                    check_expectation(case, &seen.rollback, dialect)
                        .into_iter()
                        .map(|mut m| {
                            m.detail = format!("corpus disagrees with the reference: {}", m.detail);
                            m
                        }),
                ),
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

/// Test hook: the clock check of one result column 0 against `now`.
#[cfg(test)]
pub(crate) fn check_clock_for_test(
    outcome: &mut Outcome,
    now: chrono::NaiveDateTime,
    errors: &mut Vec<String>,
) {
    check_clock(outcome, ColumnRef::Index(0), now, "result", errors);
}

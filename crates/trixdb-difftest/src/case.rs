//! Neutral case format: a superset of the DbSaci corpus golden format.
//!
//! ```text
//! -- fixture: <Oracle SQL>          (file level, run on every target)
//! -- case: <name>
//! -- source: <file>::<case>         (provenance)
//! -- setup: / -- setup?: / -- concurrent: <SQL> / -- hold: <SQL>
//! -- bind: int|float|str|null|bytes|date <value>
//! <SQL>
//! -- expect: … -- end | -- rows: N | -- rowcount: N | -- ok | -- error: ORA-nnnnn
//!  | -- expect-regex: <re> | -- differential
//! -- ordered | -- unordered         (default: ordered iff a top-level ORDER BY)
//! -- order-keys: 0,1                (partial order: rows with equal keys in
//!                                    these result columns may permute)
//! -- clock: 0 | table.column        (projected / stored clock value: checked
//!                                    against the wall clock, not compared)
//! -- verify: <SQL> => <scalar>
//! -- end
//! ```

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Group {
    pub name: String,
    pub fixtures: Vec<String>,
    pub cases: Vec<Case>,
}

#[derive(Clone, Debug)]
pub enum Step {
    Run(String),
    /// May fail (exercises mid-transaction statement errors).
    Tolerated(String),
    /// Runs on a second, committing session.
    Concurrent(String),
    /// Runs on a second session that stays open, uncommitted, holding what
    /// the statement locked while the case runs.
    Hold(String),
}

#[derive(Clone, Debug)]
pub enum Bind {
    Null,
    Int(i64),
    Float(f64),
    Str(String),
    Bytes(Vec<u8>),
    /// year, month, day, hour, minute, second
    Date(i32, u8, u8, u8, u8, u8),
}

#[derive(Clone, Debug)]
pub enum Expect {
    Ok,
    Rows(Vec<String>),
    RowRegex(String),
    RowsExactly(usize),
    RowCount(u64),
    Error(String),
    /// No authored golden: only the reference target (or cross-target
    /// consistency) decides.
    Differential,
}

/// A clock-valued field whose value legitimately differs between targets run
/// one after another. It is checked by relation (within an hour of the
/// observer's clock), never by equality. Only these named fields are relaxed:
/// everything else, stored data included, is compared as observed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClockRef {
    /// A column of the case's own result set.
    Result(usize),
    /// A stored column, read through the state snapshot of that table.
    Stored { table: String, column: String },
}

#[derive(Clone, Debug)]
pub struct Case {
    pub name: String,
    pub setup: Vec<Step>,
    pub binds: Vec<Bind>,
    pub sql: String,
    pub expect: Expect,
    pub ordered: Option<bool>,
    pub order_keys: Option<Vec<usize>>,
    pub clock: Vec<ClockRef>,
    pub verify: Option<(String, String)>,
    pub skip: bool,
}

impl Case {
    pub fn is_ordered(&self) -> bool {
        self.ordered
            .unwrap_or_else(|| has_top_level_order_by(&self.sql))
    }

    pub fn order(&self) -> crate::compare::Order {
        use crate::compare::Order;
        match (&self.order_keys, self.is_ordered()) {
            (Some(keys), _) => Order::Partial(keys.clone()),
            (None, true) => Order::Ordered,
            (None, false) => Order::Unordered,
        }
    }

    pub fn is_query(&self) -> bool {
        is_query(&self.sql)
    }

    /// Whether the case can leave state behind (so state must be compared).
    pub fn mutates(&self) -> bool {
        !self.is_query()
            || !self.setup.is_empty()
            || self.verify.is_some()
            || self.sql.to_ascii_uppercase().contains("FOR UPDATE")
    }
}

pub fn first_word(sql: &str) -> String {
    let mut rest = sql.trim_start();
    loop {
        if let Some(r) = rest.strip_prefix("--") {
            rest = r.split_once('\n').map_or("", |x| x.1).trim_start();
        } else if let Some(r) = rest.strip_prefix("/*") {
            rest = r.split_once("*/").map_or("", |x| x.1).trim_start();
        } else {
            break;
        }
    }
    rest.trim_start_matches(['(', ' ', '\n', '\r', '\t'])
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_uppercase()
}

pub fn is_query(sql: &str) -> bool {
    // `(SELECT ...) UNION (SELECT ...)` is a query too.
    let body = sql.trim_start_matches(|c: char| c == '(' || c.is_whitespace());
    matches!(
        first_word(body).as_str(),
        "SELECT" | "WITH" | "SHOW" | "DESCRIBE"
    )
}

/// `ORDER [SIBLINGS] BY` outside parentheses, literals and comments.
fn has_top_level_order_by(sql: &str) -> bool {
    let mut depth = 0i32;
    let mut top = String::new();
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                for d in chars.by_ref() {
                    if d == c {
                        break;
                    }
                }
            }
            '-' if chars.peek() == Some(&'-') => {
                for d in chars.by_ref() {
                    if d == '\n' {
                        break;
                    }
                }
            }
            '(' => depth += 1,
            ')' => depth -= 1,
            _ if depth <= 0 => top.push(c.to_ascii_uppercase()),
            _ => {}
        }
    }
    let words: Vec<&str> = top.split_whitespace().collect();
    words.windows(2).any(|w| w == ["ORDER", "BY"])
        || words.windows(3).any(|w| w == ["ORDER", "SIBLINGS", "BY"])
}

const KEYS: &[&str] = &[
    "-- case:",
    "-- source:",
    "-- fixture:",
    "-- setup:",
    "-- setup?:",
    "-- concurrent:",
    "-- hold:",
    "-- bind:",
    "-- tag:",
    "-- verify:",
    "-- expect:",
    "-- expect-regex:",
    "-- rows:",
    "-- rowcount:",
    "-- error:",
    "-- differential",
    "-- ordered",
    "-- unordered",
    "-- order-keys:",
    "-- clock:",
    "-- ok",
    "-- end",
];

fn is_directive(line: &str) -> bool {
    KEYS.iter()
        .any(|k| line == *k || (k.ends_with(':') && line.starts_with(k)))
}

fn directive<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.strip_prefix("-- ")?
        .strip_prefix(key)?
        .strip_prefix(':')
        .map(str::trim)
}

pub fn parse_group(name: &str, text: &str) -> Result<Group, String> {
    let mut group = Group {
        name: name.to_string(),
        fixtures: Vec::new(),
        cases: Vec::new(),
    };
    let mut lines = text.lines();
    let mut pending: Option<&str> = None;
    while let Some(line) = pending.take().or_else(|| lines.next()) {
        let line = line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || (line.starts_with("--") && !is_directive(line))
        {
            continue;
        }
        if let Some(sql) = directive(line, "fixture") {
            group.fixtures.push(sql.to_string());
            continue;
        }
        let Some(case_name) = directive(line, "case") else {
            return Err(format!("{name}: unexpected line outside a case: `{line}`"));
        };
        let at = format!("{name}::{case_name}");
        let mut case = Case {
            name: case_name.to_string(),
            setup: Vec::new(),
            binds: Vec::new(),
            sql: String::new(),
            expect: Expect::Differential,
            ordered: None,
            order_keys: None,
            clock: Vec::new(),
            verify: None,
            skip: false,
        };
        let mut has_expect = false;
        let mut sql = Vec::new();
        while let Some(raw) = lines.next() {
            let l = raw.trim();
            if l.starts_with("-- case:") || l.starts_with("-- fixture:") {
                pending = Some(raw);
                break;
            }
            if l.is_empty() || l.starts_with('#') || (l.starts_with("--") && !is_directive(l)) {
                continue;
            }
            let mut expect = None;
            if let Some(v) = directive(l, "setup?") {
                case.setup.push(Step::Tolerated(v.to_string()));
            } else if let Some(v) = directive(l, "setup") {
                case.setup.push(Step::Run(v.to_string()));
            } else if let Some(v) = directive(l, "concurrent") {
                case.setup.push(Step::Concurrent(v.to_string()));
            } else if let Some(v) = directive(l, "hold") {
                case.setup.push(Step::Hold(v.to_string()));
            } else if let Some(v) = directive(l, "bind") {
                case.binds
                    .push(parse_bind(v).map_err(|e| format!("{at}: {e}"))?);
            } else if directive(l, "source").is_some() {
            } else if let Some(v) = directive(l, "order-keys") {
                case.order_keys = Some(
                    v.split(',')
                        .map(|k| {
                            k.trim()
                                .parse()
                                .map_err(|_| format!("{at}: bad order key `{k}`"))
                        })
                        .collect::<Result<_, _>>()?,
                );
            } else if let Some(v) = directive(l, "clock") {
                for r in v.split(',').map(str::trim) {
                    case.clock
                        .push(match (r.parse::<usize>(), r.split_once('.')) {
                            (Ok(i), _) => ClockRef::Result(i),
                            (_, Some((t, c))) if !t.is_empty() && !c.is_empty() => {
                                ClockRef::Stored {
                                    table: t.to_ascii_lowercase(),
                                    column: c.to_ascii_lowercase(),
                                }
                            }
                            _ => return Err(format!("{at}: bad clock reference `{r}`")),
                        });
                }
            } else if let Some(v) = directive(l, "tag") {
                case.skip = v == "skip";
            } else if let Some(v) = directive(l, "verify") {
                let (q, expected) = v
                    .split_once("=>")
                    .ok_or_else(|| format!("{at}: verify needs `SQL => VALUE`"))?;
                case.verify = Some((q.trim().to_string(), expected.trim().to_string()));
            } else if let Some(v) = directive(l, "expect-regex") {
                expect = Some(Expect::RowRegex(v.to_string()));
            } else if let Some(v) = directive(l, "rows") {
                expect = Some(Expect::RowsExactly(
                    v.parse().map_err(|_| format!("{at}: bad rows `{v}`"))?,
                ));
            } else if let Some(v) = directive(l, "rowcount") {
                expect = Some(Expect::RowCount(
                    v.parse().map_err(|_| format!("{at}: bad rowcount `{v}`"))?,
                ));
            } else if let Some(v) = directive(l, "error") {
                expect = Some(Expect::Error(v.to_string()));
            } else if l == "-- ok" {
                expect = Some(Expect::Ok);
            } else if l == "-- differential" {
                expect = Some(Expect::Differential);
            } else if l == "-- ordered" {
                case.ordered = Some(true);
            } else if l == "-- unordered" {
                case.ordered = Some(false);
            } else if l == "-- expect:" {
                let mut rows = Vec::new();
                for row in lines.by_ref() {
                    if row.trim() == "-- end" {
                        break;
                    }
                    rows.push(row.trim_end().to_string());
                }
                expect = Some(Expect::Rows(rows));
            } else if l == "-- end" {
                break;
            } else {
                sql.push(raw.trim_end());
            }
            if let Some(e) = expect {
                case.expect = e;
                has_expect = true;
            }
        }
        case.sql = strip_terminator(&sql.join("\n"));
        if case.sql.is_empty() {
            return Err(format!("{at}: no SQL body"));
        }
        if !has_expect {
            return Err(format!("{at}: missing expectation"));
        }
        if group.cases.iter().any(|c| c.name == case.name) {
            return Err(format!("{at}: duplicate case"));
        }
        group.cases.push(case);
    }
    Ok(group)
}

/// A trailing `;` belongs to the file format, except on PL/SQL blocks.
fn strip_terminator(sql: &str) -> String {
    let sql = sql.trim();
    if matches!(first_word(sql).as_str(), "BEGIN" | "DECLARE")
        || sql.to_ascii_uppercase().ends_with("END;")
    {
        return sql.to_string();
    }
    sql.trim_end_matches(';').trim_end().to_string()
}

fn parse_bind(spec: &str) -> Result<Bind, String> {
    let (ty, rest) = spec.split_once(' ').unwrap_or((spec, ""));
    let rest = rest.trim();
    let bad = || format!("bad bind `{spec}`");
    Ok(match ty {
        "null" => Bind::Null,
        "int" => Bind::Int(rest.parse().map_err(|_| bad())?),
        "float" => Bind::Float(rest.parse().map_err(|_| bad())?),
        "str" => Bind::Str(rest.to_string()),
        "bytes" => {
            if rest.len() % 2 != 0 {
                return Err(bad());
            }
            Bind::Bytes(
                (0..rest.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&rest[i..i + 2], 16).map_err(|_| bad()))
                    .collect::<Result<_, _>>()?,
            )
        }
        "date" => {
            let parts: Vec<i64> = rest
                .split(['-', ' ', ':'])
                .map(|p| p.parse().map_err(|_| bad()))
                .collect::<Result<_, _>>()?;
            let get = |i: usize| parts.get(i).copied().unwrap_or(0) as u8;
            Bind::Date(
                *parts.first().ok_or_else(bad)? as i32,
                get(1),
                get(2),
                get(3),
                get(4),
                get(5),
            )
        }
        _ => return Err(bad()),
    })
}

pub fn load(dir: &Path) -> Result<Vec<Group>, String> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| format!("read {}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "sql"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let text =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            parse_group(&name, &text)
        })
        .collect()
}

fn render_bind(bind: &Bind) -> String {
    match bind {
        Bind::Null => "null".into(),
        Bind::Int(v) => format!("int {v}"),
        Bind::Float(v) => format!("float {v:?}"),
        Bind::Str(s) => format!("str {s}"),
        Bind::Bytes(b) => format!(
            "bytes {}",
            b.iter().map(|x| format!("{x:02x}")).collect::<String>()
        ),
        Bind::Date(y, mo, d, h, mi, s) => {
            format!("date {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
        }
    }
}

/// One case in the corpus file format, with the fixtures of its group, so a
/// minimized failure can be saved and run with `--corpus`. Parsing the text
/// gives the case back (see the round-trip test).
pub fn render_corpus(group: &Group, case: &Case) -> String {
    let one_line = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for f in &group.fixtures {
        out.push_str(&format!("-- fixture: {}\n", one_line(f)));
    }
    out.push_str(&format!("-- case: {}\n", case.name));
    for step in &case.setup {
        let (key, sql) = match step {
            Step::Run(s) => ("setup", s),
            Step::Tolerated(s) => ("setup?", s),
            Step::Concurrent(s) => ("concurrent", s),
            Step::Hold(s) => ("hold", s),
        };
        out.push_str(&format!("-- {key}: {}\n", one_line(sql)));
    }
    for bind in &case.binds {
        out.push_str(&format!("-- bind: {}\n", render_bind(bind)));
    }
    if let Some(ordered) = case.ordered {
        out.push_str(if ordered {
            "-- ordered\n"
        } else {
            "-- unordered\n"
        });
    }
    if let Some(keys) = &case.order_keys {
        out.push_str(&format!(
            "-- order-keys: {}\n",
            keys.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    if !case.clock.is_empty() {
        let refs: Vec<String> = case
            .clock
            .iter()
            .map(|c| match c {
                ClockRef::Result(i) => i.to_string(),
                ClockRef::Stored { table, column } => format!("{table}.{column}"),
            })
            .collect();
        out.push_str(&format!("-- clock: {}\n", refs.join(", ")));
    }
    if let Some((q, want)) = &case.verify {
        out.push_str(&format!("-- verify: {} => {want}\n", one_line(q)));
    }
    out.push_str(&case.sql);
    out.push('\n');
    let mut ends = true;
    match &case.expect {
        Expect::Differential => out.push_str("-- differential\n"),
        Expect::Ok => out.push_str("-- ok\n"),
        Expect::RowRegex(re) => out.push_str(&format!("-- expect-regex: {re}\n")),
        Expect::RowsExactly(n) => out.push_str(&format!("-- rows: {n}\n")),
        Expect::RowCount(n) => out.push_str(&format!("-- rowcount: {n}\n")),
        Expect::Error(t) => out.push_str(&format!("-- error: {t}\n")),
        Expect::Rows(rows) => {
            out.push_str("-- expect:\n");
            for r in rows {
                out.push_str(r);
                out.push('\n');
            }
            out.push_str("-- end\n");
            ends = false;
        }
    }
    if ends {
        out.push_str("-- end\n");
    }
    out
}

#[cfg(test)]
mod render_tests {
    use super::*;

    #[test]
    fn a_rendered_case_parses_back_to_the_same_case() {
        let text = "-- fixture: CREATE TABLE t (a NUMBER)\n-- fixture: INSERT INTO t VALUES (1)\n\
                    -- case: c\n-- setup: UPDATE t SET a = 2\n-- setup?: DELETE FROM t\n-- bind: int 3\n-- bind: str x y\n\
                    -- unordered\n-- clock: 0, t.a\n-- verify: SELECT a FROM t => 2\nSELECT a FROM t WHERE a = :1\n-- expect:\n2\n-- end\n\
                    -- case: d\nSELECT 1 FROM dual\n-- differential\n-- end\n";
        let group = parse_group("g", text).unwrap();
        for case in &group.cases {
            let again = parse_group("g", &render_corpus(&group, case)).unwrap();
            let back = &again.cases[0];
            assert_eq!(again.fixtures, group.fixtures);
            assert_eq!(format!("{back:?}"), format!("{case:?}"));
        }
    }
}

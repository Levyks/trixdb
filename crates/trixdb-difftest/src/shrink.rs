//! Deterministic shrinking of a failing case.
//!
//! The statement list (the group's fixture statements and the case's setup
//! steps) is reduced by delta debugging; the query is reduced clause by
//! clause. Every candidate is run through the *real* comparison (`run_group`
//! over the same targets) and kept only if the original failure (same
//! target, stage and mismatch kind) still occurs. The order of candidates is
//! fixed, so the same failure always shrinks to the same case.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use crate::case::{Case, Group, Step, render_corpus};
use crate::observe::{Profile, Stage};
use crate::run::run_group;
use crate::target::Target;

/// The failure to preserve: where it happened and what kind it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failing {
    pub target: String,
    pub stage: Stage,
    /// The mismatch kind (the signature before the colon).
    pub kind: String,
}

impl Failing {
    pub fn from_signature(target: &str, stage: Stage, signature: &str) -> Self {
        Self {
            target: target.into(),
            stage,
            kind: signature.split(':').next().unwrap_or("").into(),
        }
    }
}

#[derive(Debug)]
pub struct Shrunk {
    pub group: Group,
    pub case: Case,
    /// Comparisons run, including the confirming one.
    pub runs: usize,
    /// The budget ran out before a fixed point.
    pub exhausted: bool,
}

// ---------------------------------------------------------------------------
// Query structure
// ---------------------------------------------------------------------------

/// Byte offsets of the top-level (outside quotes and parentheses) keywords.
fn top_level_words(sql: &str) -> Vec<(usize, String)> {
    let bytes = sql.as_bytes();
    let (mut depth, mut i) = (0i32, 0usize);
    let mut quote: Option<u8> = None;
    let mut out = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'\'' | b'"' | b'`' => quote = Some(b),
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ if depth == 0
                    && b.is_ascii_alphabetic()
                    && (i == 0
                        || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_')) =>
                {
                    let end = (i..bytes.len())
                        .find(|j| !(bytes[*j].is_ascii_alphanumeric() || bytes[*j] == b'_'))
                        .unwrap_or(bytes.len());
                    out.push((i, sql[i..end].to_ascii_uppercase()));
                    i = end;
                    continue;
                }
                _ => {}
            },
        }
        i += 1;
    }
    out
}

/// Split `text` at top-level occurrences of `sep` (a word) or a comma.
fn split_top(text: &str, sep: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let (mut depth, mut start) = (0i32, 0usize);
    let mut quote: Option<u8> = None;
    let mut parts = Vec::new();
    let mut between = false; // inside BETWEEN .. AND ..: that AND is not a conjunction
    let words = top_level_words(text);
    let word_at = |i: usize| words.iter().find(|(p, _)| *p == i).map(|(_, w)| w.as_str());
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => quote = Some(b),
            b'(' => depth += 1,
            b')' => depth -= 1,
            b',' if sep == "," && depth == 0 => {
                parts.push(text[start..i].trim().to_string());
                start = i + 1;
            }
            _ if depth == 0 => match word_at(i) {
                Some("BETWEEN") => between = true,
                Some("AND") if between => between = false,
                Some(w) if w == sep && sep != "," => {
                    parts.push(text[start..i].trim().to_string());
                    start = i + w.len();
                }
                _ => {}
            },
            _ => {}
        }
    }
    parts.push(text[start..].trim().to_string());
    parts.retain(|p| !p.is_empty());
    parts
}

const CLAUSES: [&str; 6] = ["WHERE", "GROUP", "HAVING", "ORDER", "LIMIT", "FETCH"];

/// Every simpler spelling of a statement, in a fixed order. Each is a
/// candidate only: the caller keeps one if the failure persists.
pub fn reductions(sql: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let words = top_level_words(sql);
    let at = |name: &str| words.iter().find(|(_, w)| w == name).map(|(p, _)| *p);
    let clause_end = |from: usize| {
        words
            .iter()
            .find(|(p, w)| {
                *p > from
                    && (CLAUSES.contains(&w.as_str())
                        || ["UNION", "INTERSECT", "MINUS", "EXCEPT", "FOR"].contains(&w.as_str()))
            })
            .map_or(sql.len(), |(p, _)| *p)
    };
    // A set operation: each side alone.
    for (p, w) in &words {
        if ["UNION", "INTERSECT", "MINUS", "EXCEPT"].contains(&w.as_str()) {
            let right_start = if w == "UNION"
                && sql[*p + 5..]
                    .trim_start()
                    .to_ascii_uppercase()
                    .starts_with("ALL")
            {
                sql[*p + 5..]
                    .to_ascii_uppercase()
                    .find("ALL")
                    .map_or(*p + 5, |a| *p + 5 + a + 3)
            } else {
                *p + w.len()
            };
            out.push(sql[..*p].trim().to_string());
            out.push(sql[right_start..].trim().to_string());
        }
    }
    // The predicate: a single conjunct or disjunct, or none at all.
    if let Some(w) = at("WHERE") {
        let end = clause_end(w);
        let body = &sql[w + 5..end];
        for sep in ["AND", "OR"] {
            let parts = split_top(body, sep);
            if parts.len() > 1 {
                for part in &parts {
                    out.push(
                        format!(
                            "{} WHERE {part} {}",
                            sql[..w].trim_end(),
                            sql[end..].trim_start()
                        )
                        .trim()
                        .to_string(),
                    );
                }
            }
        }
        out.push(
            format!("{} {}", sql[..w].trim_end(), sql[end..].trim_start())
                .trim()
                .to_string(),
        );
    }
    // HAVING, GROUP BY, ORDER BY, row limits.
    for name in ["HAVING", "GROUP", "ORDER", "LIMIT", "FETCH"] {
        if let Some(p) = at(name) {
            let end = if name == "ORDER" || name == "LIMIT" || name == "FETCH" {
                sql.len()
            } else {
                clause_end(p)
            };
            out.push(
                format!("{} {}", sql[..p].trim_end(), sql[end..].trim_start())
                    .trim()
                    .to_string(),
            );
        }
    }
    if let Some(p) = at("DISTINCT") {
        out.push(
            format!("{}{}", &sql[..p], &sql[p + 8..])
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    // The select list, one expression fewer.
    if let (Some(s), Some(f)) = (at("SELECT"), at("FROM")) {
        let head = &sql[s + 6..f];
        let lead = if head
            .trim_start()
            .to_ascii_uppercase()
            .starts_with("DISTINCT")
        {
            "DISTINCT "
        } else {
            ""
        };
        let list = head
            .trim_start()
            .strip_prefix(lead.trim_end())
            .unwrap_or(head)
            .trim();
        let items = split_top(list, ",");
        if items.len() > 1 {
            for skip in 0..items.len() {
                let kept: Vec<&str> = items
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != skip)
                    .map(|(_, x)| x.as_str())
                    .collect();
                out.push(format!(
                    "{} {lead}{} {}",
                    sql[..s + 6].trim_end(),
                    kept.join(", "),
                    sql[f..].trim_start()
                ));
            }
        }
    }
    // Literals toward 0 and 1, one at a time.
    let bytes = sql.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None if matches!(b, b'\'' | b'"' | b'`') => quote = Some(b),
            None if b.is_ascii_digit()
                && (i == 0
                    || !(bytes[i - 1].is_ascii_alphanumeric()
                        || matches!(bytes[i - 1], b'_' | b'.' | b':'))) =>
            {
                let end = (i..bytes.len())
                    .find(|j| !bytes[*j].is_ascii_digit())
                    .unwrap_or(bytes.len());
                let followed_by_name = bytes
                    .get(end)
                    .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_' || *c == b'.');
                let literal = &sql[i..end];
                if !followed_by_name && literal != "0" && literal != "1" {
                    for to in ["0", "1"] {
                        out.push(format!("{}{to}{}", &sql[..i], &sql[end..]));
                    }
                }
                i = end;
                continue;
            }
            None => {}
        }
        i += 1;
    }
    out.retain(|c| !c.trim().is_empty() && c != sql);
    let mut seen = std::collections::BTreeSet::new();
    out.retain(|c| seen.insert(c.clone()));
    out
}

// ---------------------------------------------------------------------------
// Statement lists
// ---------------------------------------------------------------------------

/// Delta debugging over a list: the smallest sublist, found by removing
/// ever smaller chunks, for which `keeps` still holds. Deterministic.
fn ddmin<T: Clone>(items: Vec<T>, keeps: &mut dyn FnMut(&[T]) -> bool) -> Vec<T> {
    let mut items = items;
    let mut chunk = items.len().div_ceil(2).max(1);
    while !items.is_empty() {
        let mut changed = false;
        let mut start = 0;
        while start < items.len() {
            let end = (start + chunk).min(items.len());
            let trial: Vec<T> = items[..start]
                .iter()
                .chain(&items[end..])
                .cloned()
                .collect();
            if keeps(&trial) {
                items = trial;
                changed = true;
            } else {
                start = end;
            }
        }
        if chunk == 1 && !changed {
            break;
        }
        if !changed || chunk > 1 {
            chunk = (chunk / 2).max(1);
        }
    }
    items
}

struct Search<'a> {
    targets: &'a mut [Box<dyn Target>],
    profile: &'a Profile,
    want: &'a Failing,
    runs: usize,
    budget: usize,
}

impl Search<'_> {
    /// Run the real comparison on a candidate; true if the failure persists.
    async fn fails(&mut self, group: &Group, case: &Case) -> bool {
        if self.runs >= self.budget {
            return false;
        }
        self.runs += 1;
        let one = [case];
        match run_group(self.targets, group, &one, self.profile).await {
            Ok(reports) => reports.iter().any(|r| {
                r.failures.iter().any(|f| {
                    f.target == self.want.target
                        && f.stage == self.want.stage
                        && f.signature.split(':').next() == Some(self.want.kind.as_str())
                })
            }),
            Err(_) => false,
        }
    }
}

/// Shrink `case` of `group` while `want` keeps happening. `budget` bounds the
/// number of comparisons. Errors if the original does not fail as stated.
pub async fn minimize(
    targets: &mut [Box<dyn Target>],
    group: &Group,
    case: &Case,
    profile: &Profile,
    want: &Failing,
    budget: usize,
) -> Result<Shrunk, String> {
    let mut search = Search {
        targets,
        profile,
        want,
        runs: 0,
        budget,
    };
    if !search.fails(group, case).await {
        return Err(format!(
            "{}::{} does not fail with {} {} {} on a re-run; nothing to shrink",
            group.name,
            case.name,
            want.target,
            want.stage.label(),
            want.kind
        ));
    }
    let (mut group, mut case) = (group.clone(), case.clone());
    group.cases = Vec::new();
    // Two passes: statements, query, then statements again (a smaller query
    // often needs fewer fixtures).
    for _ in 0..2 {
        // Setup steps.
        let steps = std::mem::take(&mut case.setup);
        let kept = {
            let (g, c) = (group.clone(), case.clone());
            let mut keeps = |trial: &[Step]| {
                let mut c = c.clone();
                c.setup = trial.to_vec();
                futures_block(search.fails(&g, &c))
            };
            ddmin(steps, &mut keeps)
        };
        case.setup = kept;
        // Fixture statements.
        let fixtures = std::mem::take(&mut group.fixtures);
        let kept = {
            let c = case.clone();
            let base = group.clone();
            let mut keeps = |trial: &[String]| {
                let mut g = base.clone();
                g.fixtures = trial.to_vec();
                futures_block(search.fails(&g, &c))
            };
            ddmin(fixtures, &mut keeps)
        };
        group.fixtures = kept;
        // Query structure.
        'query: loop {
            for candidate in reductions(&case.sql) {
                let mut c = case.clone();
                c.sql = candidate;
                if search.fails(&group, &c).await {
                    case = c;
                    continue 'query;
                }
            }
            break;
        }
    }
    let exhausted = search.runs >= search.budget;
    Ok(Shrunk {
        group,
        case,
        runs: search.runs,
        exhausted,
    })
}

/// Drive a future to completion from inside `ddmin`'s synchronous predicate.
/// The comparison is async; the runtime is multi-threaded in a real run.
fn futures_block<F: std::future::Future<Output = bool>>(f: F) -> bool {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
}

/// The report of a shrunk failure: the seed that produced it and the
/// minimized case in corpus format.
pub fn render(
    seed_note: Option<&str>,
    original: (&Group, &Case),
    want: &Failing,
    shrunk: &Shrunk,
) -> String {
    let mut out = format!(
        "SHRUNK {}::{} ({} {} {}) in {} comparison(s){}\n",
        original.0.name,
        original.1.name,
        want.target,
        want.stage.label(),
        want.kind,
        shrunk.runs,
        if shrunk.exhausted {
            ", budget exhausted before a fixed point"
        } else {
            ""
        }
    );
    if let Some(note) = seed_note {
        out.push_str(&format!("reproduce the original: {note}\n"));
    }
    out.push_str(&format!(
        "{} statement(s) of {} and {} setup step(s) of {} remain; query {} -> {} bytes\n",
        shrunk.group.fixtures.len(),
        original.0.fixtures.len(),
        shrunk.case.setup.len(),
        original.1.setup.len(),
        original.1.sql.len(),
        shrunk.case.sql.len()
    ));
    let mut case = shrunk.case.clone();
    case.name = format!("shrunk_{}", original.1.name);
    out.push_str("---- minimized case (save as a corpus file and run with --corpus DIR) ----\n");
    out.push_str(&render_corpus(&shrunk.group, &case));
    out.push_str("---- end ----\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reductions_are_structural_and_deterministic() {
        let sql = "SELECT DISTINCT a, b, SUM(c) FROM t WHERE a > 5 AND b BETWEEN 1 AND 9 OR c IS NULL GROUP BY a, b HAVING SUM(c) > 7 ORDER BY a";
        let r = reductions(sql);
        assert_eq!(r, reductions(sql));
        // Each clause can go.
        assert!(
            r.iter()
                .any(|c| !c.contains("ORDER BY") && c.contains("HAVING"))
        );
        assert!(
            r.iter()
                .any(|c| !c.contains("HAVING") && c.contains("GROUP BY"))
        );
        assert!(
            r.iter()
                .any(|c| !c.contains("WHERE") && c.contains("GROUP BY"))
        );
        assert!(r.iter().any(|c| !c.contains("DISTINCT")));
        // A single disjunct, a single conjunct, and BETWEEN..AND stays whole.
        assert!(r.iter().any(|c| c.contains("WHERE c IS NULL ")));
        assert!(
            r.iter()
                .any(|c| c.contains("WHERE a > 5 AND b BETWEEN 1 AND 9 "))
        );
        assert!(
            !r.iter()
                .any(|c| c.contains("WHERE b BETWEEN 1 ") && !c.contains("AND 9"))
        );
        // A shorter select list, a smaller literal.
        assert!(r.iter().any(|c| c.starts_with("SELECT DISTINCT a, b FROM")));
        assert!(r.iter().any(|c| c.contains("a > 0")));
        // Nothing is the statement itself or empty.
        assert!(r.iter().all(|c| c != sql && !c.trim().is_empty()));
    }

    #[test]
    fn set_operations_reduce_to_either_side_and_quotes_are_respected() {
        let r = reductions("SELECT k FROM f UNION ALL SELECT k FROM d");
        assert!(
            r.contains(&"SELECT k FROM f".to_string())
                && r.contains(&"SELECT k FROM d".to_string()),
            "{r:?}"
        );
        let r = reductions("SELECT 'a WHERE b' FROM t");
        assert!(r.iter().all(|c| c.contains("'a WHERE b'")), "{r:?}");
        assert_eq!(
            split_top("a, f(b, c), 'x,y'", ","),
            ["a", "f(b, c)", "'x,y'"]
        );
    }

    #[test]
    fn ddmin_finds_a_minimal_sublist_deterministically() {
        // The failure needs 3 and 7 together.
        let mut keeps = |xs: &[u32]| xs.contains(&3) && xs.contains(&7);
        let all: Vec<u32> = (0..12).collect();
        assert_eq!(ddmin(all.clone(), &mut keeps), vec![3, 7]);
        let mut keeps = |xs: &[u32]| xs.contains(&3) && xs.contains(&7);
        assert_eq!(ddmin(all, &mut keeps), vec![3, 7]);
        let mut keeps = |_: &[u32]| true;
        assert!(ddmin(vec![1, 2, 3], &mut keeps).is_empty());
    }
}

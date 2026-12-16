//! Coverage counts regenerated from the live corpus and compared with the
//! reference case index (`crates/trixdb-difftest/CASES.md`): what was added,
//! removed or renamed, what moved, and which entries are specific to one
//! target. Nothing here runs a case.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::case::{self, Case, Group};

/// One row of an index table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// `group::case`, without any `@target`.
    pub id: String,
    pub target: Option<String>,
    pub file: String,
    pub line: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Section {
    pub title: String,
    pub declared: usize,
    pub entries: Vec<Entry>,
}

/// Parse the index: `## Title (N)` sections of `| [`id`](path#Lnn) | ... |` rows.
pub fn parse_index(md: &str) -> Vec<Section> {
    let heading = regex::Regex::new(r"^## (.+) \((\d+)\)\s*$").expect("static pattern");
    let row = regex::Regex::new(r"^\| \[`([^`]+)`\]\(([^)#]+)#L(\d+)\)").expect("static pattern");
    let mut out: Vec<Section> = Vec::new();
    for line in md.lines() {
        if let Some(c) = heading.captures(line) {
            out.push(Section {
                title: c[1].to_string(),
                declared: c[2].parse().unwrap_or(0),
                entries: Vec::new(),
            });
        } else if let (Some(c), Some(section)) = (row.captures(line), out.last_mut()) {
            let (id, target) = match c[1].split_once('@') {
                Some((id, t)) => (id.to_string(), Some(t.to_string())),
                None => (c[1].to_string(), None),
            };
            section.entries.push(Entry {
                id,
                target,
                file: c[2].to_string(),
                line: c[3].parse().unwrap_or(0),
            });
        }
    }
    out
}

/// A live case with where it is defined.
#[derive(Clone, Debug)]
pub struct Live {
    pub file: String,
    pub line: usize,
    pub skip: bool,
    /// The statement, whitespace-normalized: how a rename is recognised.
    pub fingerprint: String,
}

pub type Corpus = BTreeMap<String, Live>;

fn fingerprint(c: &Case) -> String {
    c.sql.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The cases of a corpus directory with their file and line.
pub fn load_corpus(dir: &Path, relative_to: &str) -> Result<Corpus, String> {
    let groups: Vec<Group> = case::load(dir)?;
    let mut out = Corpus::new();
    for group in groups {
        let path = dir.join(format!("{}.sql", group.name));
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let lines: BTreeMap<&str, usize> = text
            .lines()
            .enumerate()
            .filter_map(|(i, l)| l.trim().strip_prefix("-- case:").map(|n| (n.trim(), i + 1)))
            .collect();
        for c in &group.cases {
            out.insert(
                format!("{}::{}", group.name, c.name),
                Live {
                    file: format!("{relative_to}/{}.sql", group.name),
                    line: lines.get(c.name.as_str()).copied().unwrap_or(0),
                    skip: c.skip,
                    fingerprint: fingerprint(c),
                },
            );
        }
    }
    Ok(out)
}

/// Case ids named by a historical ledger (`case` or `case@target` per line).
pub fn ledger_ids(text: &str) -> BTreeSet<(String, Option<String>)> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty() && l.contains("::"))
        .map(|l| {
            let word = l.split_whitespace().next().unwrap_or("");
            match word.split_once('@') {
                Some((id, t)) => (id.to_string(), Some(t.to_string())),
                None => (word.to_string(), None),
            }
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct SectionReport {
    pub title: String,
    pub declared: usize,
    pub listed: usize,
    pub live: usize,
    pub removed: Vec<String>,
    /// `(old id, new id)`: gone under the old name, same statement elsewhere.
    pub renamed: Vec<(String, String)>,
    /// `(id, indexed line, live line)`.
    pub moved: Vec<(String, usize, usize)>,
    pub target_specific: Vec<String>,
    pub bad_targets: Vec<String>,
    pub skipped: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub sections: Vec<SectionReport>,
    pub live_cases: usize,
    pub live_skipped: usize,
    pub live_files: BTreeMap<String, usize>,
    /// Live cases no section names, per file.
    pub added: BTreeMap<String, Vec<String>>,
    /// Historical ledger ids missing from every section, and index ids no ledger names.
    pub ledger_only: Vec<String>,
}

/// `valid_targets` are the labels an `@target` suffix may use.
pub fn analyze(
    sections: &[Section],
    corpus: &Corpus,
    ledgers: &[BTreeSet<(String, Option<String>)>],
    valid_targets: &[&str],
) -> Report {
    let mut report = Report {
        live_cases: corpus.len(),
        ..Default::default()
    };
    for live in corpus.values() {
        *report.live_files.entry(live.file.clone()).or_default() += 1;
        report.live_skipped += usize::from(live.skip);
    }
    let by_print: BTreeMap<&str, Vec<&str>> =
        corpus.iter().fold(BTreeMap::new(), |mut m, (id, l)| {
            m.entry(l.fingerprint.as_str())
                .or_default()
                .push(id.as_str());
            m
        });
    let mut named: BTreeSet<&str> = BTreeSet::new();
    for section in sections {
        let mut r = SectionReport {
            title: section.title.clone(),
            declared: section.declared,
            listed: section.entries.len(),
            ..Default::default()
        };
        let mut seen = BTreeSet::new();
        for e in &section.entries {
            if let Some(t) = &e.target {
                r.target_specific.push(format!("{}@{t}", e.id));
                if !valid_targets.contains(&t.as_str()) {
                    r.bad_targets.push(format!("{}@{t}", e.id));
                }
            }
            if !seen.insert(e.id.clone()) {
                continue;
            }
            match corpus.get(&e.id) {
                Some(live) => {
                    named.insert(e.id.as_str());
                    r.live += 1;
                    if live.line != e.line {
                        r.moved.push((e.id.clone(), e.line, live.line));
                    }
                    if live.skip {
                        r.skipped.push(e.id.clone());
                    }
                }
                None => r.removed.push(e.id.clone()),
            }
        }
        // A removed id whose statement lives on under another name is a rename.
        r.removed.retain(|old| {
            let _ = old;
            true
        });
        report.sections.push(r);
    }
    // Renames need the old statement, which only the index's own corpus at the
    // time knew; here the best evidence is the same case name in another group.
    for r in &mut report.sections {
        let mut still = Vec::new();
        for old in std::mem::take(&mut r.removed) {
            let name = old.split_once("::").map_or(old.as_str(), |x| x.1);
            let hit = corpus.keys().find(|id| {
                id.split_once("::").is_some_and(|(_, n)| n == name) && !named.contains(id.as_str())
            });
            match hit {
                Some(new) => r.renamed.push((old, new.clone())),
                None => still.push(old),
            }
        }
        r.removed = still;
    }
    let _ = by_print;
    for (id, live) in corpus {
        if !named.contains(id.as_str()) {
            report
                .added
                .entry(live.file.clone())
                .or_default()
                .push(id.clone());
        }
    }
    let indexed: BTreeSet<&str> = sections
        .iter()
        .flat_map(|s| s.entries.iter().map(|e| e.id.as_str()))
        .collect();
    for ledger in ledgers {
        for (id, _) in ledger {
            if !indexed.contains(id.as_str()) {
                report.ledger_only.push(id.clone());
            }
        }
    }
    report.ledger_only.sort();
    report.ledger_only.dedup();
    report
}

impl Report {
    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![format!(
            "live corpus: {} case(s) in {} file(s), {} tagged skip",
            self.live_cases,
            self.live_files.len(),
            self.live_skipped
        )];
        for r in &self.sections {
            out.push(format!(
                "{}: index declares {}, lists {}, {} live; {} removed, {} renamed, {} moved, {} target-specific, {} skipped",
                r.title,
                r.declared,
                r.listed,
                r.live,
                r.removed.len(),
                r.renamed.len(),
                r.moved.len(),
                r.target_specific.len(),
                r.skipped.len()
            ));
            if r.declared != r.listed {
                out.push(format!(
                    "    the heading says {} but the table lists {}",
                    r.declared, r.listed
                ));
            }
            for id in &r.removed {
                out.push(format!("    removed: {id}"));
            }
            for (old, new) in &r.renamed {
                out.push(format!("    renamed: {old} -> {new}"));
            }
            for (id, was, now) in &r.moved {
                out.push(format!("    moved: {id} line {was} -> {now}"));
            }
            for id in &r.target_specific {
                out.push(format!("    target-specific: {id}"));
            }
            for id in &r.bad_targets {
                out.push(format!("    UNKNOWN TARGET LABEL: {id}"));
            }
        }
        let added: usize = self.added.values().map(Vec::len).sum();
        out.push(format!(
            "added since the index (live cases no section names): {added}"
        ));
        for (file, ids) in &self.added {
            out.push(format!("    {file}: {} case(s)", ids.len()));
        }
        if !self.ledger_only.is_empty() {
            out.push(format!(
                "historical ledger entries the index does not list: {}",
                self.ledger_only.join(", ")
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MD: &str = "## First (3)\n\n| Source case | Goal |\n|---|---|\n\
        | [`a::one`](../../c/corpus/a.sql#L3) | [G32](G32.md) | x |\n\
        | [`a::gone`](../../c/corpus/a.sql#L9) | [G32](G32.md) | x |\n\
        | [`a::two@tns`](../../c/corpus/a.sql#L12) | [G32](G32.md) | x |\n\
        ## Second (1)\n| [`b::old_name`](../../c/corpus/b.sql#L1) | [G33](G33.md) | x |\n";

    fn live(file: &str, line: usize) -> Live {
        Live {
            file: file.into(),
            line,
            skip: false,
            fingerprint: String::new(),
        }
    }

    #[test]
    fn the_index_is_parsed_with_targets_and_lines() {
        let s = parse_index(MD);
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].declared, s[0].entries.len()), (3, 3));
        assert_eq!(
            s[0].entries[2],
            Entry {
                id: "a::two".into(),
                target: Some("tns".into()),
                file: "../../c/corpus/a.sql".into(),
                line: 12
            }
        );
    }

    #[test]
    fn added_removed_renamed_moved_and_target_specific_are_reported() {
        let sections = parse_index(MD);
        let mut corpus = Corpus::new();
        corpus.insert("a::one".into(), live("corpus/a.sql", 5)); // moved 3 -> 5
        corpus.insert("a::two".into(), live("corpus/a.sql", 12));
        corpus.insert("c::old_name".into(), live("corpus/c.sql", 2)); // b::old_name now lives in c
        corpus.insert("a::fresh".into(), live("corpus/a.sql", 20)); // added
        let ledger: BTreeSet<_> = [
            ("a::one".to_string(), None),
            ("z::unlisted".to_string(), None),
        ]
        .into();
        let r = analyze(&sections, &corpus, &[ledger], &["memory", "tns"]);
        assert_eq!(r.sections[0].removed, ["a::gone"]);
        assert_eq!(r.sections[0].moved, [("a::one".to_string(), 3, 5)]);
        assert_eq!(r.sections[0].target_specific, ["a::two@tns"]);
        assert!(r.sections[0].bad_targets.is_empty());
        assert_eq!(
            r.sections[1].renamed,
            [("b::old_name".to_string(), "c::old_name".to_string())]
        );
        assert!(r.sections[1].removed.is_empty());
        assert_eq!(r.added["corpus/a.sql"], ["a::fresh"]);
        assert_eq!(r.ledger_only, ["z::unlisted"]);
        let text = r.lines().join("\n");
        assert!(
            text.contains("removed: a::gone")
                && text.contains("renamed: b::old_name -> c::old_name"),
            "{text}"
        );
        assert!(
            text.contains("moved: a::one line 3 -> 5")
                && text.contains("target-specific: a::two@tns"),
            "{text}"
        );
        // A bad target label is flagged.
        let r = analyze(&sections, &corpus, &[], &["memory"]);
        assert_eq!(r.sections[0].bad_targets, ["a::two@tns"]);
    }

    #[test]
    fn historical_ledgers_name_cases_with_optional_targets() {
        let ids = ledger_ids("# comment\na::x  # why\nb::y@tns\n\n");
        assert!(
            ids.contains(&("a::x".into(), None))
                && ids.contains(&("b::y".into(), Some("tns".into())))
        );
        assert_eq!(ids.len(), 2);
    }
}

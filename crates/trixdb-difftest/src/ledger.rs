//! The known-failure ledger.
//!
//! One line pins one expected mismatch, exactly:
//!
//! ```text
//! # trixdb-difftest ledger v2
//! <profile> <group::case> <target> <stage> <kind>:<16 hex>   # why
//! ```
//!
//! A run is judged against the ledger per `(profile, case, target, stage)`
//! key and mismatch signature. A new failing key, or a changed signature in a
//! known key, fails the run. A key counts as fixed only when that exact key
//! was executed and observed clean; a filter or target list that omits it
//! leaves the entry unexercised, not fixed. Ledgers of the previous format
//! (bare `case` / `case@target` lines) are historical files and are refused.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::collections::{BTreeMap, BTreeSet};

use crate::observe::{CaseKey, Stage};

pub const HEADER: &str = "# trixdb-difftest ledger v2";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub key: CaseKey,
    pub signature: String,
    pub note: String,
    pub line: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Ledger {
    pub entries: Vec<Entry>,
}

fn valid_signature(text: &str) -> bool {
    match text.split_once(':') {
        Some((kind, digest)) => {
            !kind.is_empty()
                && kind.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                && digest.len() == 16
                && digest
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        }
        None => false,
    }
}

pub fn parse(text: &str, source: &str) -> Result<Ledger, String> {
    let first = text.lines().next().map(str::trim);
    if first != Some(HEADER) {
        return Err(format!(
            "{source}: not a v2 ledger (first line must be `{HEADER}`). Bare `case` and \
             `case@target` ledgers are historical records and are no longer accepted: they name no \
             profile, stage or mismatch signature. Regenerate one from a real run with \
             --write-ledger, review it, and commit it deliberately"
        ));
    }
    let mut entries: Vec<Entry> = Vec::new();
    for (i, raw) in text.lines().enumerate().skip(1) {
        let line = i + 1;
        let (body, note) = match raw.split_once('#') {
            Some((b, n)) => (b.trim(), n.trim()),
            None => (raw.trim(), ""),
        };
        if body.is_empty() {
            continue;
        }
        let fields: Vec<&str> = body.split_whitespace().collect();
        let [profile, case, target, stage, signature] = fields[..] else {
            return Err(format!(
                "{source}:{line}: expected `profile case target stage signature`, got {} fields",
                fields.len()
            ));
        };
        let stage = Stage::parse(stage).ok_or_else(|| {
            format!(
                "{source}:{line}: unknown stage `{stage}` (one of {})",
                Stage::ALL.map(Stage::label).join(", ")
            )
        })?;
        if !valid_signature(signature) {
            return Err(format!(
                "{source}:{line}: malformed signature `{signature}`"
            ));
        }
        if crate::compare::is_infrastructure(signature) {
            return Err(format!(
                "{source}:{line}: `{signature}` describes the harness or infrastructure (a skipped target, a \
                 failed fixture, a harness fault); it is always a failure and cannot be ledgered"
            ));
        }
        if !case.contains("::") {
            return Err(format!(
                "{source}:{line}: case id `{case}` is not group::name"
            ));
        }
        let entry = Entry {
            key: CaseKey {
                profile: profile.into(),
                case: case.into(),
                target: target.into(),
                stage,
            },
            signature: signature.into(),
            note: note.into(),
            line,
        };
        if let Some(dup) = entries
            .iter()
            .find(|e| e.key == entry.key && e.signature == entry.signature)
        {
            return Err(format!(
                "{source}:{line}: duplicate of line {}: {} {}",
                dup.line, entry.key, entry.signature
            ));
        }
        entries.push(entry);
    }
    Ok(Ledger { entries })
}

/// What a run executed and what it saw, keyed by `(case, target, stage)`.
#[derive(Clone, Debug, Default)]
pub struct RunRecord {
    pub profile: String,
    /// Mismatch signatures per key.
    pub failures: BTreeMap<(String, String, Stage), BTreeSet<String>>,
    /// Stages that were actually observed (executed and not unavailable).
    pub observed: BTreeSet<(String, String, Stage)>,
    /// Targets that ran a case at all.
    pub executed: BTreeSet<(String, String)>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Judgement {
    /// Ledger file problems: the run cannot be judged (exit 2).
    pub rejected: Vec<String>,
    /// Run problems against a sound ledger (exit 1).
    pub problems: Vec<String>,
    pub known: usize,
    pub unexercised: usize,
}

#[cfg(test)]
impl Judgement {
    fn clean(&self) -> bool {
        self.rejected.is_empty() && self.problems.is_empty()
    }
}

pub fn judge(
    ledger: &Ledger,
    run: &RunRecord,
    corpus_cases: &BTreeSet<String>,
    valid_targets: &[&str],
) -> Judgement {
    let mut j = Judgement::default();
    for e in &ledger.entries {
        if crate::compare::is_infrastructure(&e.signature) {
            j.rejected.push(format!(
                "line {}: infrastructure signature `{}` cannot be ledgered",
                e.line, e.signature
            ));
        }
        if e.key.profile != run.profile {
            j.rejected.push(format!(
                "line {}: entry is for profile {} but this run is {}",
                e.line, e.key.profile, run.profile
            ));
        }
        if !valid_targets.contains(&e.key.target.as_str()) {
            j.rejected.push(format!(
                "line {}: bad target label `{}` (valid: {})",
                e.line,
                e.key.target,
                valid_targets.join(", ")
            ));
        }
        if !corpus_cases.contains(&e.key.case) {
            j.rejected.push(format!(
                "line {}: stale entry, no case `{}` in the corpus",
                e.line, e.key.case
            ));
        }
    }
    if !j.rejected.is_empty() {
        return j;
    }
    // Failures the run saw that the ledger does not pin exactly.
    for ((case, target, stage), sigs) in &run.failures {
        for sig in sigs {
            let pinned: Vec<&Entry> = ledger
                .entries
                .iter()
                .filter(|e| e.key.case == *case && e.key.target == *target && e.key.stage == *stage)
                .collect();
            if pinned.iter().any(|e| e.signature == *sig) {
                continue;
            }
            if pinned.is_empty() {
                j.problems.push(format!(
                    "new failure: {case} {target} {} {sig}",
                    stage.label()
                ));
            } else {
                j.problems.push(format!(
                    "changed signature: {case} {target} {}: expected {}, got {sig}",
                    stage.label(),
                    pinned
                        .iter()
                        .map(|e| e.signature.as_str())
                        .collect::<Vec<_>>()
                        .join(" or ")
                ));
            }
        }
    }
    // Entries the run did not reproduce.
    for e in &ledger.entries {
        let key = (e.key.case.clone(), e.key.target.clone(), e.key.stage);
        let ran = run
            .executed
            .contains(&(e.key.case.clone(), e.key.target.clone()));
        if run
            .failures
            .get(&key)
            .is_some_and(|s| s.contains(&e.signature))
        {
            j.known += 1;
        } else if !ran {
            j.unexercised += 1;
        } else if let Some(seen) = run.failures.get(&key) {
            // The key still fails, with other signatures only. Reported as
            // changed above when unpinned; a pinned sibling must not hide
            // that this entry no longer reproduces.
            let still_pinned = seen.iter().all(|sig| {
                ledger
                    .entries
                    .iter()
                    .any(|o| o.key == e.key && o.signature == *sig)
            });
            if still_pinned {
                j.problems.push(format!(
                    "stale signature: {} {} {} no longer reproduces {} (run saw {})",
                    e.key.case,
                    e.key.target,
                    e.key.stage.label(),
                    e.signature,
                    seen.iter().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
        } else if run.observed.contains(&key) {
            j.problems.push(format!(
                "unexpected pass (fixed): {} {} {}: update the ledger deliberately",
                e.key.case,
                e.key.target,
                e.key.stage.label()
            ));
        } else {
            j.problems.push(format!(
                "unobservable entry: {} {} ran but stage {} was not observed",
                e.key.case,
                e.key.target,
                e.key.stage.label()
            ));
        }
    }
    j
}

/// The text `--write-ledger` produces: a review artifact for the current
/// failures, never applied to the ledger a run is judged by.
pub fn render(
    run: &RunRecord,
    notes: &BTreeMap<(String, String, Stage, String), String>,
) -> String {
    let mut out = format!("{HEADER}\n# profile {}\n", run.profile);
    let mut infra = 0;
    for ((case, target, stage), sigs) in &run.failures {
        for sig in sigs {
            if crate::compare::is_infrastructure(sig) {
                infra += 1;
                continue;
            }
            let note = notes
                .get(&(case.clone(), target.clone(), *stage, sig.clone()))
                .map(|n| n.replace('\n', " "))
                .unwrap_or_default();
            out.push_str(&format!(
                "{} {case} {target} {} {sig}  # {note}\n",
                run.profile,
                stage.label()
            ));
        }
    }
    if infra > 0 {
        out.push_str(&format!("# {infra} infrastructure failure(s) (skipped target, failed fixture, harness fault) are not ledgerable and are omitted\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIG: &str = "rows-differ:0123456789abcdef";
    fn text(body: &str) -> String {
        format!("{HEADER}\n{body}")
    }
    fn run(failing: &[(&str, &str, Stage, &str)], clean: &[(&str, &str, Stage)]) -> RunRecord {
        let mut r = RunRecord {
            profile: "p".into(),
            ..Default::default()
        };
        for (c, t, s, sig) in failing {
            r.failures
                .entry((c.to_string(), t.to_string(), *s))
                .or_default()
                .insert(sig.to_string());
            r.observed.insert((c.to_string(), t.to_string(), *s));
            r.executed.insert((c.to_string(), t.to_string()));
        }
        for (c, t, s) in clean {
            r.observed.insert((c.to_string(), t.to_string(), *s));
            r.executed.insert((c.to_string(), t.to_string()));
        }
        r
    }
    const TARGETS: &[&str] = &["memory", "tns"];
    fn cases() -> BTreeSet<String> {
        ["g::a".to_string(), "g::b".to_string()].into()
    }

    #[test]
    fn legacy_and_malformed_ledgers_are_refused() {
        assert!(
            parse("g::a\ng::b@tns  # x\n", "f")
                .unwrap_err()
                .contains("historical")
        );
        assert!(
            parse(
                &text("p g::a memory nowhere rows-differ:0123456789abcdef\n"),
                "f"
            )
            .is_err()
        );
        assert!(parse(&text("p g::a memory execute rows-differ\n"), "f").is_err());
        assert!(
            parse(
                &text(&format!(
                    "p g::a memory execute {SIG}\np g::a memory execute {SIG}\n"
                )),
                "f"
            )
            .unwrap_err()
            .contains("duplicate")
        );
    }

    #[test]
    fn judging_new_changed_fixed_and_unexercised() {
        let l = parse(&text(&format!("p g::a tns execute {SIG}  # known\n")), "f").unwrap();
        // Exactly reproduced.
        let r = run(&[("g::a", "tns", Stage::Execute, SIG)], &[]);
        let j = judge(&l, &r, &cases(), TARGETS);
        assert!(j.clean() && j.known == 1, "{j:?}");
        // New failing target in a known case.
        let r = run(
            &[
                ("g::a", "tns", Stage::Execute, SIG),
                ("g::a", "memory", Stage::Execute, SIG),
            ],
            &[],
        );
        assert!(judge(&l, &r, &cases(), TARGETS).problems[0].starts_with("new failure"));
        // Different stage is new, not covered.
        let r = run(
            &[
                ("g::a", "tns", Stage::Describe, SIG),
                ("g::a", "tns", Stage::Execute, SIG),
            ],
            &[],
        );
        assert!(judge(&l, &r, &cases(), TARGETS).problems[0].contains("new failure"));
        // Changed signature.
        let r = run(
            &[(
                "g::a",
                "tns",
                Stage::Execute,
                "rows-differ:ffffffffffffffff",
            )],
            &[],
        );
        let j = judge(&l, &r, &cases(), TARGETS);
        assert!(
            j.problems
                .iter()
                .any(|p| p.starts_with("changed signature")),
            "{j:?}"
        );
        // Fixed needs an observation of that exact key.
        let r = run(&[], &[("g::a", "tns", Stage::Execute)]);
        assert!(judge(&l, &r, &cases(), TARGETS).problems[0].contains("unexpected pass"));
        // The case ran on another target only: not fixed, just unexercised.
        let r = run(&[], &[("g::a", "memory", Stage::Execute)]);
        let j = judge(&l, &r, &cases(), TARGETS);
        assert!(j.clean() && j.unexercised == 1, "{j:?}");
        // Nothing ran at all (filter): unexercised.
        let j = judge(&l, &run(&[], &[]), &cases(), TARGETS);
        assert!(j.clean() && j.unexercised == 1);
        // Ran, but the stage was never observed: unverifiable, not fixed.
        let mut r = run(&[], &[]);
        r.executed.insert(("g::a".into(), "tns".into()));
        assert!(judge(&l, &r, &cases(), TARGETS).problems[0].contains("unobservable"));
    }

    #[test]
    fn stale_foreign_and_mislabelled_entries_are_rejected() {
        let r = run(&[], &[]);
        for (body, want) in [
            (format!("p g::gone tns execute {SIG}\n"), "stale"),
            (format!("p g::a tsn execute {SIG}\n"), "bad target label"),
            (format!("q g::a tns execute {SIG}\n"), "profile"),
        ] {
            let l = parse(&text(&body), "f").unwrap();
            let j = judge(&l, &r, &cases(), TARGETS);
            assert!(j.rejected.iter().any(|m| m.contains(want)), "{body}: {j:?}");
        }
    }
}

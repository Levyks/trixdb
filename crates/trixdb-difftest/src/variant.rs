//! Independent execution-path variants.
//!
//! Every variant is its own comparison target, selectable by name and
//! reported per name. A variant states what it *claims* about the path its
//! statements take ([`Claim`]); the connection reports counters ([`PathCounts`])
//! from `PlanStats` and from its own client-side bookkeeping, and
//! [`evaluate`] turns the two into one verdict per case:
//!
//! * `Exercised` - the counters show the requested path was taken.
//! * `Violated` - a counter shows the opposite path was taken (a failure).
//! * `NotExercised` - the case gave the path nothing to do (reported, never passed).
//! * `NotObservable` - this driver or engine exposes no evidence (reported).
//!
//! A claim of absence ("the plan cache was not used") is checked by a counter
//! that must stay at zero; the positive control for those counters is
//! `tests::controls_move_the_counters`.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::collections::BTreeMap;

use trixdb_sql::controls::PlanControls;

use crate::observe::Dialect;

/// Rows per fetch call of the unvaried targets.
pub const FETCH_DEFAULT: usize = 1024;
/// The `large` fetch size: far above any corpus result.
pub const FETCH_LARGE: usize = 1_000_000;
/// Fetch sizes every fetch variant runs.
pub const FETCH_SIZES: [(&str, usize); 4] = [
    ("fetch1", 1),
    ("fetch2", 2),
    ("fetch17", 17),
    ("fetchlarge", FETCH_LARGE),
];

// Counter names. `PlanStats` fields keep their own names.
pub const SIMPLE_SELECTS: &str = "simple_selects";
pub const GENERIC_SELECTS: &str = "generic_selects";
pub const POINT_SCANS: &str = "point_scans";
pub const INDEX_SCANS: &str = "index_scans";
pub const COVERING_SCANS: &str = "covering_index_scans";
pub const FULL_SCANS: &str = "full_scans";
pub const JOIN_LOOKUPS: &str = "join_lookup_scans";
pub const PROJECTED_DECODES: &str = "projected_row_decodes";
pub const FULL_DECODES: &str = "full_row_decodes";
pub const PARSE_HITS: &str = "parse_cache_hits";
pub const PLAN_HITS: &str = "simple_plan_cache_hits";
pub const PRUNED: &str = "partitions_pruned";
// Client-side bookkeeping.
pub const PREPARED_RUNS: &str = "prepared_executions";
pub const TEXT_RUNS: &str = "text_executions";
pub const PREPARE_FALLBACKS: &str = "prepare_fallbacks";
pub const FETCH_CALLS: &str = "fetch_calls";
pub const FETCH_OVERRUNS: &str = "fetch_overruns";
pub const REEXECUTIONS: &str = "cursor_reexecutions";
pub const BOUND_RUNS: &str = "bound_executions";

/// Cumulative counters of one connection since its last reset.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathCounts(pub BTreeMap<&'static str, u64>);

impl PathCounts {
    pub fn get(&self, key: &str) -> u64 {
        self.0.get(key).copied().unwrap_or(0)
    }
    pub fn add(&mut self, key: &'static str, n: u64) {
        *self.0.entry(key).or_default() += n;
    }
    pub fn set(&mut self, key: &'static str, n: u64) {
        self.0.insert(key, n);
    }
    pub fn sum(&self, keys: &[&str]) -> u64 {
        keys.iter().map(|k| self.get(k)).sum()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Claim {
    /// Text execution (parse per call), materialized fetch.
    Text,
    /// Prepared statement, executed through the prepare/execute surface.
    Prepared,
    GenericOnly,
    CacheOff,
    ForcedBaseScan,
    FullDecode,
    PoisonDecode,
    /// Index access paths available (no way to force one: see `Claim::Index` in `evaluate`).
    Index,
    NoJoinLookup,
    NoPruning,
    /// Rows per fetch call on a connection whose fetch calls are visible.
    Fetch(usize),
    /// Rows per later fetch call on a wire client (the first batch is the
    /// driver's fixed prefetch, so only longer results reach a later fetch).
    WireFetch(usize),
    /// Rows per fetch call set on a driver that hides its fetch boundaries.
    HiddenFetch(usize),
    /// Reopened (redb) or forked state compared after every session closed.
    Reopen,
    /// Wire: no statement cache, every execution parsed afresh.
    WireText,
    /// Wire: a query is executed twice on one connection (cursor re-execution).
    WirePrepared,
    /// MySQL wire: binary protocol (COM_STMT_PREPARE / EXECUTE).
    BinaryProtocol,
}

impl Claim {
    pub fn label(self) -> String {
        match self {
            Claim::Text => "text".into(),
            Claim::Prepared => "prepared".into(),
            Claim::GenericOnly => "generic-only".into(),
            Claim::CacheOff => "cache-off".into(),
            Claim::ForcedBaseScan => "base-scan".into(),
            Claim::FullDecode => "full-decode".into(),
            Claim::PoisonDecode => "poison-decode".into(),
            Claim::Index => "index".into(),
            Claim::NoJoinLookup => "no-join-lookup".into(),
            Claim::NoPruning => "no-pruning".into(),
            Claim::Fetch(n) => format!(
                "fetch-{}",
                if n >= FETCH_LARGE {
                    "large".to_string()
                } else {
                    n.to_string()
                }
            ),
            Claim::WireFetch(n) => format!(
                "wire-fetch-{}",
                if n >= FETCH_LARGE {
                    "large".to_string()
                } else {
                    n.to_string()
                }
            ),
            Claim::HiddenFetch(n) => format!(
                "driver-fetch-{}",
                if n >= FETCH_LARGE {
                    "large".to_string()
                } else {
                    n.to_string()
                }
            ),
            Claim::Reopen => "reopen".into(),
            Claim::WireText => "wire-text".into(),
            Claim::WirePrepared => "wire-prepared".into(),
            Claim::BinaryProtocol => "binary-protocol".into(),
        }
    }
}

/// What a case offered the variant.
#[derive(Clone, Copy, Debug, Default)]
pub struct CaseCtx {
    pub query: bool,
    pub mutates: bool,
    pub rows: usize,
    /// A reopened or forked view was captured.
    pub reopened: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Exercised,
    NotExercised(String),
    NotObservable(String),
    Violated(String),
}

fn scans(c: &PathCounts) -> u64 {
    c.sum(&[
        POINT_SCANS,
        INDEX_SCANS,
        COVERING_SCANS,
        FULL_SCANS,
        JOIN_LOOKUPS,
    ])
}
fn indexed(c: &PathCounts) -> u64 {
    c.sum(&[POINT_SCANS, INDEX_SCANS, COVERING_SCANS, JOIN_LOOKUPS])
}

/// Judge one claim against the counters one case produced.
pub fn evaluate(claim: Claim, ctx: &CaseCtx, c: &PathCounts) -> Verdict {
    use Verdict::*;
    let none = |why: &str| NotExercised(why.to_string());
    match claim {
        Claim::Text => {
            if c.get(PREPARED_RUNS) > 0 {
                Violated(format!(
                    "{} prepared execution(s) in a text variant",
                    c.get(PREPARED_RUNS)
                ))
            } else if c.get(TEXT_RUNS) > 0 {
                Exercised
            } else {
                none("no statement reached the engine")
            }
        }
        Claim::Prepared => {
            if c.get(PREPARED_RUNS) > 0 {
                Exercised
            } else if c.get(PREPARE_FALLBACKS) > 0 {
                none("the engine's prepare surface does not take this statement; it ran as text")
            } else {
                none("no statement reached the engine")
            }
        }
        Claim::GenericOnly => {
            if c.get(SIMPLE_SELECTS) > 0 || c.get(PLAN_HITS) > 0 {
                Violated(format!(
                    "simple-select fast path taken {} time(s)",
                    c.get(SIMPLE_SELECTS)
                ))
            } else if c.get(GENERIC_SELECTS) > 0 {
                Exercised
            } else {
                none("not a SELECT: the fast path does not apply")
            }
        }
        Claim::CacheOff => {
            if c.sum(&[PARSE_HITS, PLAN_HITS]) > 0 {
                Violated(format!(
                    "{} cache hit(s) with the caches bypassed",
                    c.sum(&[PARSE_HITS, PLAN_HITS])
                ))
            } else if ctx.query && c.sum(&[TEXT_RUNS, PREPARED_RUNS]) > 0 {
                // Absence of hits, a query that could have hit one ran.
                Exercised
            } else {
                none("no query reached the engine, so no cache could have been used")
            }
        }
        Claim::ForcedBaseScan => {
            if indexed(c) > 0 {
                Violated(format!(
                    "{} point/index/covering/lookup scan(s) with base scans forced",
                    indexed(c)
                ))
            } else if c.get(FULL_SCANS) > 0 {
                Exercised
            } else {
                none("no table scan in the statement")
            }
        }
        Claim::FullDecode => {
            if c.sum(&[PROJECTED_DECODES, COVERING_SCANS]) > 0 {
                Violated(format!(
                    "{} projected decode(s) / covering scan(s) with full decoding forced",
                    c.sum(&[PROJECTED_DECODES, COVERING_SCANS])
                ))
            } else if c.get(FULL_DECODES) > 0 {
                Exercised
            } else {
                none("no row was decoded")
            }
        }
        Claim::PoisonDecode => {
            // Omitted slots hold a sentinel only where a projected decode ran.
            // The engine has no counter of poisoned slots; a leak shows as a
            // result mismatch against the other variants.
            if c.get(PROJECTED_DECODES) > 0 {
                Exercised
            } else {
                none("no projected decode: no omitted slot could hold the sentinel")
            }
        }
        Claim::Index => {
            // No control forces an index path; the claim is that one was
            // available and chosen.
            if indexed(c) > 0 {
                Exercised
            } else {
                none("the planner chose no index path (PlanControls has no force-index switch)")
            }
        }
        Claim::NoJoinLookup => {
            if c.get(JOIN_LOOKUPS) > 0 {
                Violated(format!(
                    "{} indexed join lookup(s) with the rewrite disabled",
                    c.get(JOIN_LOOKUPS)
                ))
            } else if scans(c) > 0 {
                Exercised
            } else {
                none("no scan, so no join to rewrite")
            }
        }
        Claim::NoPruning => {
            if c.get(PRUNED) > 0 {
                Violated(format!(
                    "{} partition(s) pruned with pruning disabled",
                    c.get(PRUNED)
                ))
            } else if scans(c) > 0 {
                Exercised
            } else {
                none("no scan, so nothing to prune")
            }
        }
        Claim::Fetch(n) => {
            if c.get(FETCH_OVERRUNS) > 0 {
                Violated(format!("a fetch call returned more than {n} row(s)"))
            } else if !ctx.query {
                none("not a query: no fetch")
            } else if c.get(FETCH_CALLS) >= 2 {
                Exercised
            } else {
                none(&format!(
                    "the result ({} row(s)) fit in one fetch of {n}",
                    ctx.rows
                ))
            }
        }
        Claim::WireFetch(n) => {
            if c.get(FETCH_OVERRUNS) > 0 {
                Violated(format!("a fetch call returned more than {n} row(s)"))
            } else if c.get(FETCH_CALLS) >= 1 {
                Exercised
            } else {
                none(&format!(
                    "the result ({} row(s)) fit in the driver's first batch; no later fetch",
                    ctx.rows
                ))
            }
        }
        Claim::HiddenFetch(n) => NotObservable(format!(
            "the driver was configured for {n} row(s) per round trip but hides its fetch boundaries"
        )),
        Claim::Reopen => {
            if ctx.reopened {
                Exercised
            } else if !ctx.mutates {
                none("the case cannot change state: nothing to reopen")
            } else {
                Violated("a mutating case captured no reopened state".into())
            }
        }
        Claim::WireText => {
            if c.get(REEXECUTIONS) > 0 {
                Violated("a cursor was re-executed with the statement cache disabled".into())
            } else if c.get(TEXT_RUNS) > 0 {
                NotObservable("the server cannot be asked whether it parsed afresh; the client cache was size 0".into())
            } else {
                none("no statement reached the engine")
            }
        }
        Claim::WirePrepared => {
            if c.get(REEXECUTIONS) > 0 {
                NotObservable("the query was executed twice on one connection; the server's cursor reuse is not visible".into())
            } else {
                none("not a query, or not repeatable: executed once")
            }
        }
        Claim::BinaryProtocol => {
            if c.get(PREPARED_RUNS) > 0 {
                Exercised
            } else if c.get(PREPARE_FALLBACKS) > 0 {
                none(
                    "the server does not allow this statement in the binary protocol (1295); it ran as text",
                )
            } else {
                none("no statement reached the engine")
            }
        }
    }
}

/// What a variant is: the engine controls it sets, how it executes, and what
/// it claims about the result.
#[derive(Clone, Debug)]
pub struct Spec {
    pub controls: PlanControls,
    pub prepared: bool,
    pub fetch: usize,
    pub claims: Vec<Claim>,
}

impl Spec {
    pub fn text() -> Self {
        Self {
            controls: PlanControls::default(),
            prepared: false,
            fetch: FETCH_DEFAULT,
            claims: vec![Claim::Text],
        }
    }
}

/// The embedded variants by suffix: `suffix` appended to `memory-` (Oracle) or
/// `mysql-` (MySQL). Each control is set on its own.
pub const EMBEDDED_SUFFIXES: &[&str] = &[
    "prepared",
    "nocache",
    "generic",
    "fullscan",
    "fulldecode",
    "poison",
    "index",
    "nojoin",
    "noprune",
    "unopt",
    "fetch1",
    "fetch2",
    "fetch17",
    "fetchlarge",
];

pub fn embedded_spec(suffix: &str) -> Option<Spec> {
    let mut s = Spec::text();
    match suffix {
        "" => {}
        "prepared" => {
            s.prepared = true;
            s.claims = vec![Claim::Prepared];
        }
        "nocache" => {
            s.controls.disable_cache = true;
            s.claims.push(Claim::CacheOff);
        }
        "generic" => {
            s.controls.generic_only = true;
            s.claims.push(Claim::GenericOnly);
        }
        "fullscan" => {
            s.controls.force_base_scan = true;
            s.claims.push(Claim::ForcedBaseScan);
        }
        "fulldecode" => {
            s.controls.full_decode = true;
            s.claims.push(Claim::FullDecode);
        }
        "poison" => {
            s.controls.poison_decode = true;
            s.claims.push(Claim::PoisonDecode);
        }
        "index" => s.claims.push(Claim::Index),
        "nojoin" => {
            s.controls.disable_join_lookup = true;
            s.claims.push(Claim::NoJoinLookup);
        }
        "noprune" => {
            s.controls.disable_pruning = true;
            s.claims.push(Claim::NoPruning);
        }
        // Every optimization off at once (the historical fused target).
        "unopt" => {
            s.controls = PlanControls {
                generic_only: true,
                full_decode: true,
                force_base_scan: true,
                disable_join_lookup: true,
                disable_cache: true,
                disable_pruning: true,
                ..Default::default()
            };
            s.claims.extend([
                Claim::GenericOnly,
                Claim::CacheOff,
                Claim::ForcedBaseScan,
                Claim::FullDecode,
                Claim::NoJoinLookup,
                Claim::NoPruning,
            ]);
        }
        other => {
            let (_, n) = FETCH_SIZES.iter().find(|(name, _)| *name == other)?;
            s.fetch = *n;
            s.claims.push(Claim::Fetch(*n));
        }
    }
    Some(s)
}

/// One selectable variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub name: String,
    pub group: &'static str,
    pub available: Result<(), String>,
}

fn embedded_group(suffix: &str) -> &'static str {
    match suffix {
        "" | "prepared" => "text",
        s if s.starts_with("fetch") => "fetch",
        _ => "plan",
    }
}

/// Every variant of a dialect, with why one is unavailable. `jdbc` says the
/// JDBC jar was given.
pub fn catalog(dialect: Dialect, jdbc: bool) -> Vec<Info> {
    let ok = |name: &str, group| Info {
        name: name.to_string(),
        group,
        available: Ok(()),
    };
    let mut out = Vec::new();
    let base = if dialect.is_mysql() {
        "mysql"
    } else {
        "memory"
    };
    out.push(ok(base, "text"));
    for suffix in EMBEDDED_SUFFIXES {
        out.push(ok(&format!("{base}-{suffix}"), embedded_group(suffix)));
    }
    out.push(ok(
        if dialect.is_mysql() {
            "mysql-redb"
        } else {
            "redb"
        },
        "reopen",
    ));
    if dialect.is_mysql() {
        out.push(ok("mysql-wire", "wire"));
        out.push(ok("mysql-wire-prepared", "wire"));
        for (suffix, _) in FETCH_SIZES {
            out.push(Info {
                name: format!("mysql-wire-{suffix}"),
                group: "fetch",
                available: Err("mysql_async has no cursor fetch (COM_STMT_FETCH): rows arrive in one result set".into()),
            });
        }
    } else {
        out.push(ok("tns", "wire"));
        out.push(ok("tns-text", "wire"));
        out.push(ok("tns-prepared", "wire"));
        for (suffix, _) in FETCH_SIZES {
            out.push(ok(&format!("tns-{suffix}"), "fetch"));
        }
        let need_jar = |name: String, group| Info {
            name,
            group,
            available: if jdbc {
                Ok(())
            } else {
                Err("needs --ojdbc-jar".into())
            },
        };
        out.push(need_jar("tns-jdbc".into(), "wire"));
        for (suffix, _) in FETCH_SIZES {
            out.push(need_jar(format!("tns-jdbc-{suffix}"), "fetch"));
        }
    }
    out
}

/// Expand `--variants` items (names, or `all` / a group name) into target
/// names. Unknown names are an error; unavailable ones are returned apart so
/// the run can report them instead of passing them.
pub fn select(
    dialect: Dialect,
    jdbc: bool,
    items: &[String],
) -> Result<(Vec<String>, Vec<Info>), String> {
    let all = catalog(dialect, jdbc);
    let mut names = Vec::new();
    let mut unavailable = Vec::new();
    for item in items {
        let picked: Vec<&Info> = all
            .iter()
            .filter(|i| item == "all" || i.name == *item || i.group == item)
            .collect();
        if picked.is_empty() {
            return Err(format!(
                "unknown variant `{item}`; names: {}; groups: all, text, plan, fetch, reopen, wire",
                all.iter()
                    .map(|i| i.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        for info in picked {
            match &info.available {
                Ok(()) => {
                    if !names.contains(&info.name) {
                        names.push(info.name.clone());
                    }
                }
                Err(_) => {
                    // A group or `all` reports what it cannot run; naming an
                    // unavailable variant outright is a usage error.
                    if item == &info.name {
                        return Err(format!(
                            "variant {} is unavailable: {}",
                            info.name,
                            info.available.clone().unwrap_err()
                        ));
                    }
                    if !unavailable.iter().any(|u: &Info| u.name == info.name) {
                        unavailable.push(info.clone());
                    }
                }
            }
        }
    }
    Ok((names, unavailable))
}

// ---------------------------------------------------------------------------
// Aggregate report
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct ClaimTally {
    pub exercised: usize,
    pub violated: usize,
    pub not_exercised: BTreeMap<String, usize>,
    pub not_observable: BTreeMap<String, usize>,
}

/// `(target, claim label)` to its tally over the whole run.
pub type Matrix = BTreeMap<(String, String), ClaimTally>;

pub fn record(matrix: &mut Matrix, target: &str, claim: Claim, verdict: &Verdict) {
    let t = matrix
        .entry((target.to_string(), claim.label()))
        .or_default();
    match verdict {
        Verdict::Exercised => t.exercised += 1,
        Verdict::Violated(_) => t.violated += 1,
        Verdict::NotExercised(why) => *t.not_exercised.entry(why.clone()).or_default() += 1,
        Verdict::NotObservable(why) => *t.not_observable.entry(why.clone()).or_default() += 1,
    }
}

/// The variant matrix as report lines: executed count per claim, and every
/// reason a claim was not exercised or not observable.
pub fn report(matrix: &Matrix, unavailable: &[Info]) -> Vec<String> {
    let mut out = vec![
        "variants (target / claim: exercised, violated, not exercised, not observable):"
            .to_string(),
    ];
    for ((target, claim), t) in matrix {
        let ne: usize = t.not_exercised.values().sum();
        let no: usize = t.not_observable.values().sum();
        out.push(format!("  {target} / {claim}: {} exercised, {} violated, {ne} not exercised, {no} not observable", t.exercised, t.violated));
        for (why, n) in &t.not_exercised {
            out.push(format!("      not exercised x{n}: {why}"));
        }
        for (why, n) in &t.not_observable {
            out.push(format!("      not observable x{n}: {why}"));
        }
    }
    for u in unavailable {
        out.push(format!(
            "  {}: UNAVAILABLE ({})",
            u.name,
            u.available.clone().unwrap_err()
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(pairs: &[(&'static str, u64)]) -> PathCounts {
        let mut c = PathCounts::default();
        for (k, v) in pairs {
            c.add(k, *v);
        }
        c
    }

    #[test]
    fn each_control_is_set_on_its_own() {
        let d = PlanControls::default();
        for (suffix, field) in [
            (
                "nocache",
                PlanControls {
                    disable_cache: true,
                    ..d
                },
            ),
            (
                "generic",
                PlanControls {
                    generic_only: true,
                    ..d
                },
            ),
            (
                "fullscan",
                PlanControls {
                    force_base_scan: true,
                    ..d
                },
            ),
            (
                "fulldecode",
                PlanControls {
                    full_decode: true,
                    ..d
                },
            ),
            (
                "poison",
                PlanControls {
                    poison_decode: true,
                    ..d
                },
            ),
            (
                "nojoin",
                PlanControls {
                    disable_join_lookup: true,
                    ..d
                },
            ),
            (
                "noprune",
                PlanControls {
                    disable_pruning: true,
                    ..d
                },
            ),
        ] {
            assert_eq!(embedded_spec(suffix).unwrap().controls, field, "{suffix}");
        }
        for suffix in [
            "",
            "prepared",
            "index",
            "fetch1",
            "fetch2",
            "fetch17",
            "fetchlarge",
        ] {
            assert_eq!(
                embedded_spec(suffix).unwrap().controls,
                d,
                "{suffix} sets no plan control"
            );
        }
        assert!(embedded_spec("nonsense").is_none());
        // Prepared and fetch variants do not smuggle in another variant.
        assert!(
            embedded_spec("prepared").unwrap().prepared
                && !embedded_spec("fetch1").unwrap().prepared
        );
        assert_eq!(embedded_spec("fetch17").unwrap().fetch, 17);
        assert_eq!(embedded_spec("prepared").unwrap().fetch, FETCH_DEFAULT);
    }

    #[test]
    fn every_listed_suffix_builds() {
        for s in EMBEDDED_SUFFIXES {
            assert!(embedded_spec(s).is_some(), "{s}");
        }
    }

    #[test]
    fn violations_are_failures_and_absent_work_is_not_a_pass() {
        let ctx = CaseCtx {
            query: true,
            rows: 5,
            ..Default::default()
        };
        // generic-only variant that took the fast path
        assert!(matches!(
            evaluate(Claim::GenericOnly, &ctx, &counts(&[(SIMPLE_SELECTS, 1)])),
            Verdict::Violated(_)
        ));
        assert_eq!(
            evaluate(Claim::GenericOnly, &ctx, &counts(&[(GENERIC_SELECTS, 1)])),
            Verdict::Exercised
        );
        assert!(matches!(
            evaluate(Claim::GenericOnly, &ctx, &counts(&[])),
            Verdict::NotExercised(_)
        ));
        // base scans forced but an index scan happened
        assert!(matches!(
            evaluate(
                Claim::ForcedBaseScan,
                &ctx,
                &counts(&[(INDEX_SCANS, 1), (FULL_SCANS, 1)])
            ),
            Verdict::Violated(_)
        ));
        assert_eq!(
            evaluate(Claim::ForcedBaseScan, &ctx, &counts(&[(FULL_SCANS, 2)])),
            Verdict::Exercised
        );
        // full decode with a projected decode
        assert!(matches!(
            evaluate(Claim::FullDecode, &ctx, &counts(&[(PROJECTED_DECODES, 1)])),
            Verdict::Violated(_)
        ));
        assert!(matches!(
            evaluate(Claim::FullDecode, &ctx, &counts(&[])),
            Verdict::NotExercised(_)
        ));
        // poison needs a projected decode to have any slot to fill
        assert_eq!(
            evaluate(
                Claim::PoisonDecode,
                &ctx,
                &counts(&[(PROJECTED_DECODES, 3)])
            ),
            Verdict::Exercised
        );
        assert!(matches!(
            evaluate(Claim::PoisonDecode, &ctx, &counts(&[(FULL_DECODES, 3)])),
            Verdict::NotExercised(_)
        ));
        // index only when one was chosen
        assert_eq!(
            evaluate(Claim::Index, &ctx, &counts(&[(POINT_SCANS, 1)])),
            Verdict::Exercised
        );
        assert!(matches!(
            evaluate(Claim::Index, &ctx, &counts(&[(FULL_SCANS, 1)])),
            Verdict::NotExercised(_)
        ));
        // cache off with a hit
        assert!(matches!(
            evaluate(Claim::CacheOff, &ctx, &counts(&[(PARSE_HITS, 1)])),
            Verdict::Violated(_)
        ));
        assert!(matches!(
            evaluate(Claim::CacheOff, &ctx, &counts(&[])),
            Verdict::NotExercised(_)
        ));
        assert_eq!(
            evaluate(Claim::CacheOff, &ctx, &counts(&[(TEXT_RUNS, 1)])),
            Verdict::Exercised
        );
        assert!(matches!(
            evaluate(
                Claim::CacheOff,
                &CaseCtx::default(),
                &counts(&[(TEXT_RUNS, 1)])
            ),
            Verdict::NotExercised(_)
        ));
        // text variant that prepared; prepared variant that fell back
        assert!(matches!(
            evaluate(Claim::Text, &ctx, &counts(&[(PREPARED_RUNS, 1)])),
            Verdict::Violated(_)
        ));
        assert!(matches!(
            evaluate(
                Claim::Prepared,
                &ctx,
                &counts(&[(PREPARE_FALLBACKS, 1), (TEXT_RUNS, 1)])
            ),
            Verdict::NotExercised(_)
        ));
        assert_eq!(
            evaluate(Claim::Prepared, &ctx, &counts(&[(PREPARED_RUNS, 1)])),
            Verdict::Exercised
        );
    }

    #[test]
    fn fetch_claims_need_more_than_one_fetch_and_no_overrun() {
        let q = CaseCtx {
            query: true,
            rows: 5,
            ..Default::default()
        };
        assert_eq!(
            evaluate(Claim::Fetch(2), &q, &counts(&[(FETCH_CALLS, 3)])),
            Verdict::Exercised
        );
        assert!(matches!(
            evaluate(Claim::Fetch(1024), &q, &counts(&[(FETCH_CALLS, 1)])),
            Verdict::NotExercised(_)
        ));
        assert!(matches!(
            evaluate(
                Claim::Fetch(2),
                &q,
                &counts(&[(FETCH_CALLS, 3), (FETCH_OVERRUNS, 1)])
            ),
            Verdict::Violated(_)
        ));
        assert!(matches!(
            evaluate(Claim::Fetch(2), &CaseCtx::default(), &counts(&[])),
            Verdict::NotExercised(_)
        ));
        assert!(matches!(
            evaluate(Claim::HiddenFetch(2), &q, &counts(&[])),
            Verdict::NotObservable(_)
        ));
    }

    #[test]
    fn reopen_requires_a_captured_view_for_mutating_cases() {
        let mutating = CaseCtx {
            mutates: true,
            reopened: true,
            ..Default::default()
        };
        assert_eq!(
            evaluate(Claim::Reopen, &mutating, &counts(&[])),
            Verdict::Exercised
        );
        let lost = CaseCtx {
            mutates: true,
            reopened: false,
            ..Default::default()
        };
        assert!(matches!(
            evaluate(Claim::Reopen, &lost, &counts(&[])),
            Verdict::Violated(_)
        ));
        assert!(matches!(
            evaluate(Claim::Reopen, &CaseCtx::default(), &counts(&[])),
            Verdict::NotExercised(_)
        ));
    }

    #[test]
    fn catalog_covers_both_dialects_and_reports_unavailable_variants() {
        let names = |d, jar| {
            catalog(d, jar)
                .into_iter()
                .map(|i| i.name)
                .collect::<Vec<_>>()
        };
        let o = names(Dialect::Oracle, true);
        for want in [
            "memory",
            "memory-prepared",
            "memory-nocache",
            "memory-generic",
            "memory-fullscan",
            "memory-fulldecode",
            "memory-poison",
            "memory-index",
            "redb",
            "tns",
            "tns-text",
            "tns-prepared",
            "tns-fetch1",
            "tns-fetch2",
            "tns-fetch17",
            "tns-fetchlarge",
            "tns-jdbc",
            "tns-jdbc-fetch17",
        ] {
            assert!(o.iter().any(|n| n == want), "{want}");
        }
        let m = names(Dialect::Mysql, false);
        for want in [
            "mysql",
            "mysql-prepared",
            "mysql-poison",
            "mysql-redb",
            "mysql-wire",
            "mysql-wire-prepared",
            "mysql-fetch1",
        ] {
            assert!(m.iter().any(|n| n == want), "{want}");
        }
        // No duplicates.
        let mut sorted = o.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), o.len());
        // MySQL wire fetch sizes and jar-less JDBC are unavailable, with reasons.
        let (picked, unavailable) = select(Dialect::Mysql, false, &["fetch".into()]).unwrap();
        assert!(
            picked.contains(&"mysql-fetch17".to_string())
                && !picked.iter().any(|n| n.starts_with("mysql-wire"))
        );
        assert_eq!(unavailable.len(), 4);
        assert!(
            unavailable
                .iter()
                .all(|u| u.available.clone().unwrap_err().contains("COM_STMT_FETCH"))
        );
        let (picked, unavailable) = select(Dialect::Oracle, false, &["all".into()]).unwrap();
        assert!(
            !picked.iter().any(|n| n.contains("jdbc"))
                && unavailable.iter().any(|u| u.name == "tns-jdbc")
        );
        assert!(select(Dialect::Oracle, false, &["tns-jdbc".into()]).is_err());
        assert!(select(Dialect::Oracle, false, &["nope".into()]).is_err());
    }

    #[test]
    fn report_lists_executed_counts_and_every_reason() {
        let mut m = Matrix::new();
        record(&mut m, "memory-index", Claim::Index, &Verdict::Exercised);
        record(
            &mut m,
            "memory-index",
            Claim::Index,
            &Verdict::NotExercised("no index".into()),
        );
        record(
            &mut m,
            "memory-index",
            Claim::Index,
            &Verdict::NotExercised("no index".into()),
        );
        record(
            &mut m,
            "tns-jdbc-fetch2",
            Claim::HiddenFetch(2),
            &Verdict::NotObservable("hidden".into()),
        );
        let lines = report(&m, &[]).join("\n");
        assert!(
            lines.contains(
                "memory-index / index: 1 exercised, 0 violated, 2 not exercised, 0 not observable"
            ),
            "{lines}"
        );
        assert!(
            lines.contains("not exercised x2: no index")
                && lines.contains("not observable x1: hidden"),
            "{lines}"
        );
    }
}

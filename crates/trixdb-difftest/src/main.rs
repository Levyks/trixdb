//! `difftest`: run the corpus on a reference and TrixDB and fail on any difference.
//!
//! Exit status: 0 clean, 1 mismatches (or, with `--ledger`, a failure set that
//! differs from the ledger, or a `--require-*` that was not met), 2 the
//! harness itself could not run.

#[allow(unused_imports)]
mod case;
mod compare;
mod coverage;
mod r#gen;
mod ledger;
mod mysql;
mod mysql_sandbox;
mod observe;
mod oracle;
mod render;
mod run;
#[cfg(test)]
mod selftest;
mod shrink;
mod target;
mod variant;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use crate::case::{Case, Expect, Group};
use crate::mysql_sandbox::{Backend, DockerBackend, Image, Lessee, combine};
use crate::observe::{Dialect, Profile};
use crate::oracle::JdbcJar;
use crate::target::{Memory, Redb, Target, Tns, WireSpec};

const USAGE: &str = "difftest [options]
  --targets LIST   comma-separated target names. Oracle dialect: memory, memory-prepared,
                   memory-unopt, redb, tns, oracle, tns-jdbc (needs --ojdbc-jar) and the
                   variants below. MySQL dialect: mysql, mysql-wire, mariadb|mysql-reference.
                   Default: memory,memory-prepared,memory-unopt,redb,tns (oracle: mysql,mysql-wire),
                   plus tns-jdbc with --ojdbc-jar and oracle with TRIXDB_ORACLE.
  --variants LIST  add independent execution-path variants, each its own reported target:
                   all, or a group (text, plan, fetch, reopen, wire), or names such as
                   memory-nocache, memory-generic, memory-fullscan, memory-fulldecode,
                   memory-poison, memory-index, memory-fetch1|2|17|large, tns-text,
                   tns-prepared, tns-fetch1|2|17|large, tns-jdbc-fetchN, mysql-prepared,
                   mysql-wire-prepared (mysql dialect: mysql- instead of memory-).
                   Unavailable variants are reported, never passed.
  --dialect NAME   oracle (default) or mysql
  --managed-mysql IMAGE
                   mysql dialect: launch, own and remove a disposable local reference container
                   (mariadb:11.8, mariadb:11.8.9, mariadb:12.3, mysql:8.4; never pulled) and
                   compare against it. Needs TRIXDB_MYSQL_DISPOSABLE=1.
  --managed-oracle IMAGE
                   oracle dialect: the same for gvenzl/oracle-xe:11 | :11-full
                   (Oracle 11g) or gvenzl/oracle-free:23 | :23-slim | :23-slim-faststart. Needs --ojdbc-jar and
                   TRIXDB_ORACLE_DISPOSABLE=1. One real reference per invocation.
  --ojdbc-jar PATH absolute path of the JDBC thin jar (no environment fallback)
  --corpus DIR     case files (default: the crate's corpus/)
  --filter TEXT    only cases whose group::name contains TEXT
  --ledger FILE    known failures (v2 format); fail on any new failure, changed signature,
                   stale signature, fixed entry or unobservable entry
  --write-ledger FILE
                   write the current failures as a v2 ledger for review; never overwrites
  --generate SEED  run generated workloads (either dialect); repeatable
  --holdout SEED   the held-out space: another schema, shapes, values and stream
  --count N        cases per generated set (default 200)
  --observations FILE
                   write what each case observed as JSON: the reference's typed answer and
                   every target's verdict; never overwrites
  --shrink BUDGET  re-run up to BUDGET comparisons to minimize each of the first failing
                   cases, printing the seed and the minimized case in corpus format
  --require-reference
                   fail (exit 1, or 2 if none was requested) unless a reference server judged
                   every case that ran
  --require-targets LIST
                   fail unless each named target executed every selected case
  --coverage CASES.md
                   regenerate coverage counts from the live corpus and compare with the index
Oracle external reference: TRIXDB_ORACLE=host:port/service, TRIXDB_ORACLE_ADMIN=user/password and
TRIXDB_ORACLE_DISPOSABLE=1 (user CORPUS is dropped and recreated), plus --ojdbc-jar.";

#[derive(Debug)]
struct Args {
    targets: Vec<String>,
    corpus: PathBuf,
    filter: String,
    ledger: Option<PathBuf>,
    write_ledger: Option<PathBuf>,
    observations: Option<PathBuf>,
    generate: Vec<(u64, bool)>,
    count: usize,
    mysql: bool,
    /// The owned reference to launch; `None` keeps every run offline (or
    /// uses an external disposable Oracle named by the environment).
    managed: Option<Image>,
    ojdbc: Option<JdbcJar>,
    /// Variants a group or `all` named that cannot run, with why.
    unavailable: Vec<variant::Info>,
    shrink: usize,
    require_reference: bool,
    require_targets: Vec<String>,
    coverage: Option<PathBuf>,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            corpus: PathBuf::new(),
            filter: String::new(),
            ledger: None,
            write_ledger: None,
            observations: None,
            generate: Vec::new(),
            count: 200,
            mysql: false,
            managed: None,
            ojdbc: None,
            unavailable: Vec::new(),
            shrink: 0,
            require_reference: false,
            require_targets: Vec::new(),
            coverage: None,
        }
    }
}

/// Environment facts consulted while resolving options. Injected so the
/// resolution is a pure function and testable without touching the process.
#[derive(Clone, Copy, Default)]
struct Ambient {
    /// `TRIXDB_ORACLE` names an external Oracle server.
    oracle: bool,
    oracle_disposable: bool,
    mysql_disposable: bool,
    legacy_mysql_endpoint: bool,
}

impl Ambient {
    fn from_process() -> Self {
        let set = |name: &str| std::env::var_os(name).is_some();
        let one = |name: &str| std::env::var(name).as_deref() == Ok("1");
        Self {
            oracle: set("TRIXDB_ORACLE"),
            oracle_disposable: one("TRIXDB_ORACLE_DISPOSABLE"),
            mysql_disposable: one("TRIXDB_MYSQL_DISPOSABLE"),
            legacy_mysql_endpoint: set("TRIXDB_MYSQL") || set("TRIXDB_MYSQL_ADMIN"),
        }
    }
}

const MYSQL_REFERENCES: [&str; 2] = ["mariadb", "mysql-reference"];

fn args() -> Result<Args, String> {
    parse_args(std::env::args().skip(1), Ambient::from_process())
}

fn dialect_of(args: &Args) -> Dialect {
    if args.mysql {
        Dialect::Mysql
    } else {
        Dialect::Oracle
    }
}

/// Reference target names a ledger may name in a dialect.
fn references(dialect: Dialect) -> &'static [&'static str] {
    match dialect {
        Dialect::Oracle => &["oracle"],
        Dialect::Mysql => &MYSQL_REFERENCES,
    }
}

/// Target labels a ledger may name in this dialect.
fn valid_targets(dialect: Dialect) -> Vec<String> {
    let mut names: Vec<String> = variant::catalog(dialect, true)
        .into_iter()
        .map(|i| i.name)
        .collect();
    names.extend(references(dialect).iter().map(|s| s.to_string()));
    names
}

/// Collect every option first, then resolve: argument order is immaterial.
fn parse_args(argv: impl IntoIterator<Item = String>, ambient: Ambient) -> Result<Args, String> {
    let mut targets: Option<Vec<String>> = None;
    let mut corpus: Option<PathBuf> = None;
    let mut dialect: Option<String> = None;
    let mut managed_mysql: Vec<String> = Vec::new();
    let mut managed_oracle: Vec<String> = Vec::new();
    let mut variants: Vec<String> = Vec::new();
    let mut jar: Option<String> = None;
    let mut out = Args::default();
    let mut it = argv.into_iter();
    while let Some(flag) = it.next() {
        if flag == "--help" {
            return Err(USAGE.into());
        }
        if flag == "--require-reference" {
            out.require_reference = true;
            continue;
        }
        let value = it.next().ok_or(format!("{flag} needs a value\n{USAGE}"))?;
        let seed = || value.parse().map_err(|_| format!("bad seed `{value}`"));
        match flag.as_str() {
            "--targets" => {
                if targets
                    .replace(value.split(',').map(str::to_string).collect())
                    .is_some()
                {
                    return Err("--targets given twice".into());
                }
            }
            "--variants" => variants.extend(value.split(',').map(str::to_string)),
            "--corpus" => corpus = Some(value.into()),
            "--dialect" => {
                if dialect.replace(value).is_some() {
                    return Err("--dialect given twice".into());
                }
            }
            "--managed-mysql" => managed_mysql.push(value),
            "--managed-oracle" => managed_oracle.push(value),
            "--ojdbc-jar" => {
                if jar.replace(value).is_some() {
                    return Err("--ojdbc-jar given twice".into());
                }
            }
            "--filter" => out.filter = value,
            "--ledger" => out.ledger = Some(value.into()),
            "--write-ledger" => out.write_ledger = Some(value.into()),
            "--observations" => out.observations = Some(value.into()),
            "--generate" => out.generate.push((seed()?, false)),
            "--holdout" => out.generate.push((seed()?, true)),
            "--count" => out.count = value.parse().map_err(|_| "bad count".to_string())?,
            "--shrink" => {
                out.shrink = value.parse().map_err(|_| "bad shrink budget".to_string())?
            }
            "--require-targets" => out
                .require_targets
                .extend(value.split(',').map(str::to_string)),
            "--coverage" => out.coverage = Some(value.into()),
            _ => return Err(format!("unknown option {flag}\n{USAGE}")),
        }
    }
    if out.coverage.is_some() {
        // A report from files only: nothing else is resolved.
        out.corpus =
            corpus.unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("corpus"));
        return Ok(out);
    }
    out.mysql = match dialect.as_deref() {
        None | Some("oracle") => false,
        Some("mysql") => true,
        Some(other) => return Err(format!("unknown dialect `{other}`")),
    };
    let dialect = dialect_of(&out);
    out.ojdbc = jar.as_deref().map(JdbcJar::parse).transpose()?;

    if managed_mysql.len() + managed_oracle.len() > 1 {
        return Err("more than one --managed-* reference: one owned reference per run".into());
    }
    if let Some(image) = managed_mysql.pop() {
        if !out.mysql {
            return Err("--managed-mysql needs --dialect mysql".into());
        }
        if !ambient.mysql_disposable {
            return Err(format!(
                "--managed-mysql {image} creates and removes a container and resets databases in it; \
                 set TRIXDB_MYSQL_DISPOSABLE=1 (child environment only) to confirm"
            ));
        }
        if ambient.legacy_mysql_endpoint {
            return Err(
                "TRIXDB_MYSQL / TRIXDB_MYSQL_ADMIN are no longer accepted: the reference is \
                        always a fresh container owned by this run, never an existing server. \
                        Unset them and use --managed-mysql IMAGE"
                    .into(),
            );
        }
        let image = Image::parse(&image)?;
        if image.product().is_oracle() {
            return Err(format!(
                "--managed-mysql takes a MySQL or MariaDB image, not {}",
                image.reference()
            ));
        }
        out.managed = Some(image);
    }
    if let Some(image) = managed_oracle.pop() {
        if out.mysql {
            return Err("--managed-oracle needs the oracle dialect".into());
        }
        let image = Image::parse(&image)?;
        if !image.product().is_oracle() {
            return Err(format!(
                "--managed-oracle takes an Oracle image, not {}",
                image.reference()
            ));
        }
        if !ambient.oracle_disposable {
            return Err(format!(
                "--managed-oracle {} creates and removes a container and recreates the CORPUS user in it; \
                 set TRIXDB_ORACLE_DISPOSABLE=1 (child environment only) to confirm",
                image.reference()
            ));
        }
        if ambient.oracle {
            return Err("TRIXDB_ORACLE names an existing server and cannot be combined with --managed-oracle: \
                        one real reference per run. Unset it"
                .into());
        }
        if out.ojdbc.is_none() {
            return Err("--managed-oracle needs --ojdbc-jar PATH (absolute)".into());
        }
        out.managed = Some(image);
    }

    let jdbc = out.ojdbc.is_some();
    let explicit = targets.is_some();
    let mut names = targets.unwrap_or_else(|| {
        let defaults: Vec<&str> = if out.mysql {
            vec!["mysql", "mysql-wire"]
        } else {
            let mut d = vec!["memory", "memory-prepared", "memory-unopt", "redb", "tns"];
            if jdbc {
                d.push("tns-jdbc");
            }
            if ambient.oracle {
                d.push("oracle");
            }
            d
        };
        defaults.iter().map(|s| s.to_string()).collect()
    });
    let (picked, unavailable) = variant::select(dialect, jdbc, &variants)?;
    out.unavailable = unavailable;
    for name in picked {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let _ = explicit;

    let own = valid_targets(dialect);
    let other = valid_targets(if out.mysql {
        Dialect::Oracle
    } else {
        Dialect::Mysql
    });
    let mut seen = BTreeSet::new();
    for name in &names {
        if !seen.insert(name.as_str()) {
            return Err(format!("duplicate target `{name}`"));
        }
        if !own.contains(name) {
            return Err(if other.contains(name) {
                format!(
                    "target `{name}` does not belong to the {} dialect",
                    if out.mysql { "mysql" } else { "oracle" }
                )
            } else {
                format!("unknown target `{name}`")
            });
        }
        if name.starts_with("tns-jdbc") && !jdbc {
            return Err(format!("target `{name}` needs --ojdbc-jar PATH (absolute)"));
        }
    }
    let aliases: Vec<&String> = names
        .iter()
        .filter(|n| MYSQL_REFERENCES.contains(&n.as_str()))
        .collect();
    match (out.mysql, &out.managed, aliases.as_slice()) {
        (true, _, [_, _, ..]) => {
            return Err("conflicting reference targets: mariadb and mysql-reference".into());
        }
        (true, None, [alias]) => {
            return Err(format!(
                "target `{alias}` needs an owned reference: pass --managed-mysql IMAGE \
                 (an address or environment variable cannot select one)"
            ));
        }
        (true, Some(image), [alias]) if alias.as_str() != image.target_name() => {
            return Err(format!(
                "target `{alias}` conflicts with --managed-mysql {}, which is `{}`",
                image.reference(),
                image.target_name()
            ));
        }
        (true, Some(image), []) => names.push(image.target_name().to_string()),
        (false, Some(image), _) => {
            if !names.iter().any(|n| n == "oracle") {
                names.push(image.target_name().to_string());
            }
        }
        (false, None, _) if names.iter().any(|n| n == "oracle") => {
            if !ambient.oracle {
                return Err("target oracle needs a reference: --managed-oracle IMAGE (owned, disposable) or \
                            TRIXDB_ORACLE=host:port/service with TRIXDB_ORACLE_DISPOSABLE=1"
                    .into());
            }
            if !ambient.oracle_disposable {
                return Err("target oracle drops and recreates user CORPUS on an external server; set \
                            TRIXDB_ORACLE_DISPOSABLE=1 only for a throwaway server, or use --managed-oracle IMAGE"
                    .into());
            }
            if !jdbc {
                return Err("target oracle needs --ojdbc-jar PATH (absolute)".into());
            }
        }
        _ => {}
    }
    for required in &out.require_targets {
        if !names.contains(required) {
            return Err(format!(
                "--require-targets names `{required}`, which this run does not include"
            ));
        }
    }
    if out.require_reference
        && !names
            .iter()
            .any(|n| references(dialect).contains(&n.as_str()))
    {
        return Err(
            "--require-reference: no reference target is part of this run \
                    (add --managed-mysql / --managed-oracle IMAGE, or TRIXDB_ORACLE)"
                .into(),
        );
    }
    out.targets = names;
    out.corpus = corpus.unwrap_or_else(|| {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("corpus");
        if out.mysql { base.join("mysql") } else { base }
    });
    Ok(out)
}

type Built = (Vec<Box<dyn Target>>, Option<Lessee>);

/// The run's profile: what the reference server reported, else the
/// configured settings. Pure over the reference target.
fn profile_of(dialect: Dialect, reference: Option<&dyn Target>) -> Profile {
    match reference.and_then(|t| t.build().map(|b| (b, t.settings()))) {
        Some((build, Some(settings))) => Profile::observed(dialect, build, settings),
        Some((build, None)) => {
            let mut profile = Profile::new(dialect);
            profile.build = Some(build);
            profile
        }
        None => Profile::new(dialect),
    }
}

/// One offline target by name, or `None` for a reference name.
fn offline(
    name: &str,
    dialect: Dialect,
    profile: &Arc<Profile>,
    jar: Option<&JdbcJar>,
) -> Result<Option<Box<dyn Target>>, String> {
    let is_reference = references(dialect).contains(&name);
    if is_reference {
        return Ok(None);
    }
    let embedded = |base: &str| -> Option<Box<dyn Target>> {
        let suffix = if name == base {
            ""
        } else {
            name.strip_prefix(base)?.strip_prefix('-')?
        };
        let spec = variant::embedded_spec(suffix)?;
        Some(Box::new(Memory::new(name, spec, profile.clone())))
    };
    let target: Option<Box<dyn Target>> = if dialect.is_mysql() {
        match name {
            "mysql-redb" => Some(Box::new(Redb::new(name, profile.clone()))),
            "mysql-wire" => Some(Box::new(mysql::MysqlWire::new(
                name,
                false,
                profile.clone(),
            ))),
            "mysql-wire-prepared" => {
                Some(Box::new(mysql::MysqlWire::new(name, true, profile.clone())))
            }
            _ => embedded("mysql"),
        }
    } else if name == "redb" {
        Some(Box::new(Redb::new(name, profile.clone())))
    } else if let Some(rest) = name.strip_prefix("tns-jdbc") {
        let prefetch = match rest {
            "" => None,
            _ => variant::FETCH_SIZES
                .iter()
                .find(|(n, _)| Some(*n) == rest.strip_prefix('-'))
                // A million-row prefetch would size the driver's buffers by it.
                .map(|(_, n)| (*n).min(10_000)),
        };
        if !rest.is_empty() && prefetch.is_none() {
            None
        } else {
            let jar = jar.ok_or_else(|| format!("target {name} needs --ojdbc-jar"))?;
            Some(Box::new(oracle::TnsJdbc::new(
                name,
                prefetch,
                profile.clone(),
                jar,
            )?))
        }
    } else if name == "tns" || name.starts_with("tns-") {
        let suffix = name
            .strip_prefix("tns")
            .and_then(|s| s.strip_prefix('-'))
            .unwrap_or("");
        WireSpec::named(suffix)
            .map(|spec| Box::new(Tns::new(name, spec, profile.clone())) as Box<dyn Target>)
    } else {
        embedded("memory")
    };
    target
        .map(Some)
        .ok_or_else(|| format!("unknown target `{name}`"))
}

async fn targets(args: &Args, backend: &dyn Fn() -> Box<dyn Backend>) -> Result<Built, String> {
    let dialect = dialect_of(args);
    let mut out: Vec<Box<dyn Target>> = Vec::new();
    let mut lease = None;
    // The reference is launched first: its reported settings are the run's
    // profile, which every other target is built with.
    let wants_reference = args
        .targets
        .iter()
        .any(|n| references(dialect).contains(&n.as_str()));
    if wants_reference {
        if dialect.is_mysql() {
            let image = args
                .managed
                .clone()
                .ok_or("reference target without an owned lease")?;
            let (reference, handle) = mysql::Reference::launch(backend(), image).await?;
            out.push(Box::new(reference));
            lease = Some(handle);
        } else {
            let jar = args
                .ojdbc
                .as_ref()
                .ok_or("target oracle needs --ojdbc-jar")?;
            if let Some(image) = args.managed.clone() {
                let (reference, handle) = oracle::Oracle::launch(backend(), image, jar).await?;
                out.push(Box::new(reference));
                lease = Some(handle);
            } else {
                let spec = std::env::var("TRIXDB_ORACLE")
                    .map_err(|_| "target oracle needs TRIXDB_ORACLE".to_string())?;
                let admin =
                    std::env::var("TRIXDB_ORACLE_ADMIN").unwrap_or_else(|_| "system/oracle".into());
                let disposable = std::env::var("TRIXDB_ORACLE_DISPOSABLE").as_deref() == Ok("1");
                out.push(Box::new(oracle::Oracle::external(
                    &spec, &admin, disposable, jar,
                )?));
            }
        }
    }
    let profile = Arc::new(profile_of(dialect, out.first().map(|t| &**t)));
    for name in &args.targets {
        if let Some(target) = offline(name, dialect, &profile, args.ojdbc.as_ref())? {
            out.push(target);
        }
    }
    // The reference runs first so the others are judged against it.
    out.sort_by_key(|t| !t.is_reference());
    Ok((out, lease))
}

/// Build the targets, compare, then always release what this run owns.
async fn run(args: Args) -> Result<bool, String> {
    if let Some(index) = &args.coverage {
        return coverage_report(&args, index);
    }
    let jar = args.ojdbc.clone();
    let (mut built, lease) =
        targets(&args, &move || Box::new(DockerBackend::new(jar.clone()))).await?;
    let compared = tokio::select! {
        result = compare(&args, &mut built) => result,
        _ = tokio::signal::ctrl_c() => Err("interrupted".to_string()),
    };
    // Environments are closed per case; drop the targets before removal.
    drop(built);
    let cleanup = match &lease {
        Some(lease) => lease.cleanup().await,
        None => Ok(()),
    };
    combine(compared, cleanup)
}

/// `--coverage`: the live corpus against the handoff index, no case is run.
fn coverage_report(args: &Args, index: &std::path::Path) -> Result<bool, String> {
    let md = std::fs::read_to_string(index).map_err(|e| format!("{}: {e}", index.display()))?;
    let sections = coverage::parse_index(&md);
    if sections.is_empty() {
        return Err(format!(
            "{}: no `## Title (N)` sections with case tables",
            index.display()
        ));
    }
    let base = args.corpus.clone();
    let mut corpus = coverage::load_corpus(&base, "corpus")?;
    let mysql_dir = base.join("mysql");
    if mysql_dir.is_dir() {
        // Group names repeat across the two corpora (`dml`, `types`): the
        // MySQL ones are keyed apart by their directory.
        for (id, live) in coverage::load_corpus(&mysql_dir, "corpus/mysql")? {
            corpus.insert(format!("mysql/{id}"), live);
        }
    }
    // MySQL entries are indexed under their group name alone; map them.
    let mut sections = sections;
    for section in &mut sections {
        if section
            .entries
            .iter()
            .any(|e| e.file.contains("/corpus/mysql/"))
        {
            for e in &mut section.entries {
                e.id = format!("mysql/{}", e.id);
            }
        }
    }
    let ledgers: Vec<_> = [
        "expected-failures.oracle-23.txt",
        "expected-failures.oracle-11.txt",
        "expected-failures.mysql-8.txt",
    ]
    .iter()
    .filter_map(|f| std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(f)).ok())
    .map(|t| coverage::ledger_ids(&t))
    .collect();
    let valid: Vec<String> = valid_targets(Dialect::Oracle)
        .into_iter()
        .chain(valid_targets(Dialect::Mysql))
        .collect();
    let valid: Vec<&str> = valid.iter().map(String::as_str).collect();
    let report = coverage::analyze(&sections, &corpus, &ledgers, &valid);
    for line in report.lines() {
        println!("{line}");
    }
    Ok(true)
}

/// Run the corpus (or generated workloads) over the targets and judge the
/// typed observations and, if given, the ledger.
async fn compare(args: &Args, targets: &mut [Box<dyn Target>]) -> Result<bool, String> {
    if targets.is_empty() {
        return Err("no targets".into());
    }
    let dialect = dialect_of(args);
    let profile = profile_of(
        dialect,
        targets.iter().find(|t| t.is_reference()).map(|t| &**t),
    );
    let has_reference = targets.iter().any(|t| t.is_reference());
    let groups: Vec<Group> = if args.generate.is_empty() {
        case::load(&args.corpus)?
    } else {
        args.generate
            .iter()
            .map(|&(seed, holdout)| r#gen::generate(dialect, seed, args.count, holdout))
            .collect()
    };
    // Every id in the corpus, filtered or not: a ledger entry naming anything
    // else is stale, and a repeated id would make a key ambiguous.
    let mut corpus_cases = BTreeSet::new();
    for group in &groups {
        for c in &group.cases {
            if !corpus_cases.insert(format!("{}::{}", group.name, c.name)) {
                return Err(format!("duplicate case id {}::{}", group.name, c.name));
            }
        }
    }

    let mut reports: Vec<run::CaseReport> = Vec::new();
    let mut skipped_cases = 0;
    for group in &groups {
        let cases: Vec<&Case> = group
            .cases
            .iter()
            .filter(|c| format!("{}::{}", group.name, c.name).contains(&args.filter))
            .filter(|c| {
                skipped_cases += usize::from(c.skip);
                !c.skip
            })
            .collect();
        if cases.is_empty() {
            continue;
        }
        for report in run::run_group(targets, group, &cases, &profile).await? {
            if !report.failures.is_empty() {
                println!("FAIL {}", report.id);
                for failure in &report.failures {
                    println!("    {}", failure.line());
                }
            }
            reports.push(report);
        }
    }
    if reports.is_empty() {
        return Err("no case ran".into());
    }
    let build = targets
        .iter()
        .find(|t| t.is_reference())
        .and_then(|t| t.build());
    if has_reference && build.is_none() {
        return Err("the reference target did not report its server build".into());
    }
    // What was asked for is what answered: a MariaDB server is never MySQL
    // evidence, nor an 11g instance Free evidence.
    if let Some(image) = &args.managed
        && !profile.is_evidence_for(image.evidence_product())
    {
        return Err(format!(
            "the reference reports {:?}, which is not evidence for the requested image {}",
            profile.build.as_ref().map(|b| b.id()),
            image.reference()
        ));
    }
    let pid = profile.id();

    let mut record = ledger::RunRecord {
        profile: pid.clone(),
        ..Default::default()
    };
    let mut notes = BTreeMap::new();
    let (mut failed_cases, mut skipped_runs) = (0, 0);
    let mut conversions: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut matrix = variant::Matrix::new();
    let (mut never_compared, mut legacy_only) = (0usize, 0usize);
    let mut executed_by: BTreeMap<String, usize> = BTreeMap::new();
    let mut probe_totals = [0usize; 5]; // runs, skipped, errors, via index, tables without metadata
    for r in &reports {
        failed_cases += usize::from(!r.failures.is_empty());
        skipped_runs += r.skipped.len();
        never_compared += usize::from(r.differential && !r.reference_ran);
        legacy_only += usize::from(!r.differential && !r.reference_ran);
        for t in &r.executed {
            record.executed.insert((r.id.clone(), t.clone()));
            *executed_by.entry(t.clone()).or_default() += 1;
        }
        for (t, s) in &r.observed {
            record.observed.insert((r.id.clone(), t.clone(), *s));
        }
        for f in &r.failures {
            record
                .failures
                .entry((r.id.clone(), f.target.clone(), f.stage))
                .or_default()
                .insert(f.signature.clone());
            notes.insert(
                (r.id.clone(), f.target.clone(), f.stage, f.signature.clone()),
                f.detail
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(140)
                    .collect::<String>(),
            );
        }
        for (name, n) in &r.conversions {
            *conversions.entry(name).or_default() += n;
        }
        for (target, claim, verdict) in &r.paths {
            variant::record(&mut matrix, target, *claim, verdict);
        }
        for (_, _, p) in &r.probes {
            probe_totals[0] += p.probes;
            probe_totals[1] += p.skipped;
            probe_totals[2] += p.errors.len();
            probe_totals[3] += p.via_index.map_or(0, |n| n as usize);
            probe_totals[4] += usize::from(p.unavailable.is_some());
        }
    }
    println!(
        "{} cases, {} passed, {} failed, {skipped_cases} skipped by tag, {skipped_runs} target runs skipped; targets: {}",
        reports.len(),
        reports.len() - failed_cases,
        failed_cases,
        args.targets.join(","),
    );
    for line in profile.report() {
        println!("{line}");
    }
    for (name, n) in &conversions {
        let (reason, _) = match compare::CONVERSIONS.iter().find(|c| c.name == *name) {
            Some(c) => (c.reason, ()),
            None => (
                if *name == "class-unmodelled" {
                    "a column type class one side does not model; only name, family, precision, scale and nullability were compared"
                } else {
                    ""
                },
                (),
            ),
        };
        println!("conversion {name} applied in {n} case(s): {reason}");
    }
    if !has_reference {
        println!("oracle: UNVERIFIED (no reference server in this run)");
    }
    println!(
        "reference coverage: {never_compared} differential case(s) never compared with a reference; \
         {legacy_only} case(s) judged only by authored legacy text"
    );
    println!(
        "index probes: {} run, {} key(s) skipped, {} mismatch(es), {} through an index (embedded counters), {} view(s) without index metadata",
        probe_totals[0], probe_totals[1], probe_totals[2], probe_totals[3], probe_totals[4]
    );
    if !matrix.is_empty() || !args.unavailable.is_empty() {
        for line in variant::report(&matrix, &args.unavailable) {
            println!("{line}");
        }
    }
    let gaps = target::grant_gaps();
    if !gaps.is_empty() {
        println!(
            "grants the TrixDB wire account could not be given (the reference has them): {}",
            gaps.join("; ")
        );
    }

    let mut unmet: Vec<String> = Vec::new();
    if args.require_reference {
        let missing = reports.iter().filter(|r| !r.reference_ran).count();
        if !has_reference || missing > 0 {
            unmet.push(format!(
                "--require-reference: {missing} of {} case(s) were not judged by a reference",
                reports.len()
            ));
        }
    }
    for t in &args.require_targets {
        let n = executed_by.get(t).copied().unwrap_or(0);
        if n != reports.len() {
            unmet.push(format!(
                "--require-targets: {t} executed {n} of {} case(s)",
                reports.len()
            ));
        }
    }
    for line in &unmet {
        println!("REQUIRED {line}");
    }

    if let Some(path) = &args.observations {
        write_new(path, &observations(&profile, &args.targets, &reports))
            .map_err(|e| format!("--observations {}: {e}", path.display()))?;
    }

    if let Some(path) = &args.write_ledger {
        if Some(path) == args.ledger.as_ref() {
            return Err("--write-ledger must not name the --ledger file".into());
        }
        let text = ledger::render(&record, &notes);
        write_new(path, &text).map_err(|e| format!("--write-ledger {}: {e}", path.display()))?;
    }

    if args.shrink > 0 {
        shrink_failures(args, targets, &groups, &reports, &profile).await;
    }

    let mut clean = unmet.is_empty();
    let Some(path) = &args.ledger else {
        return Ok(clean && record.failures.is_empty());
    };
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let parsed = ledger::parse(&text, &path.display().to_string())?;
    let valid = valid_targets(dialect);
    let valid: Vec<&str> = valid.iter().map(String::as_str).collect();
    let judged = ledger::judge(&parsed, &record, &corpus_cases, &valid);
    for message in &judged.rejected {
        println!("LEDGER rejected: {message}");
    }
    for message in &judged.problems {
        println!("LEDGER {message}");
    }
    println!(
        "ledger: {} known failures reproduced, {} entries not exercised by this run",
        judged.known, judged.unexercised
    );
    if !judged.rejected.is_empty() {
        return Err(format!("ledger {} cannot judge this run", path.display()));
    }
    clean &= judged.problems.is_empty();
    Ok(clean)
}

/// A review artifact never replaces an existing file.
fn write_new(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
}

/// The run as a record other tools read. A target that agrees with the
/// reference is `match`; any other verdict lists its differences.
fn observations(profile: &Profile, targets: &[String], reports: &[run::CaseReport]) -> String {
    use serde_json::json;
    let cases: serde_json::Map<String, serde_json::Value> = reports
        .iter()
        .map(|report| {
            let verdicts: serde_json::Map<String, serde_json::Value> = report
                .executed
                .iter()
                .chain(report.skipped.iter().map(|(target, _)| target))
                .map(|target| {
                    let differences: Vec<String> = report
                        .failures
                        .iter()
                        .filter(|failure| failure.target == *target)
                        .map(|failure| failure.line())
                        .collect();
                    let verdict = if !report.executed.contains(target) {
                        json!("not run")
                    } else if differences.is_empty() {
                        json!("match")
                    } else {
                        json!(differences)
                    };
                    (target.clone(), verdict)
                })
                .collect();
            (
                report.id.clone(),
                json!({
                    "judged_by_reference": report.reference_ran,
                    "reference": report.reference,
                    "targets": verdicts,
                }),
            )
        })
        .collect();
    let record = json!({
        "profile": profile.id(),
        "environment": profile.report(),
        "targets": targets,
        "cases": cases,
    });
    format!("{record:#}\n")
}

/// Minimize the first failing cases (at most three), printing each with the
/// seed that produced it and the minimized case in corpus format.
async fn shrink_failures(
    args: &Args,
    targets: &mut [Box<dyn Target>],
    groups: &[Group],
    reports: &[run::CaseReport],
    profile: &Profile,
) {
    let mut shown = 0;
    for report in reports {
        if shown == 3 {
            break;
        }
        let Some(failure) = report.failures.iter().find(|f| {
            !compare::is_infrastructure(&f.signature)
                && targets
                    .iter()
                    .any(|t| t.name() == f.target && !t.is_reference())
        }) else {
            continue;
        };
        let Some((gname, cname)) = report.id.split_once("::") else {
            continue;
        };
        let Some(group) = groups.iter().find(|g| g.name == gname) else {
            continue;
        };
        let Some(case) = group.cases.iter().find(|c| c.name == cname) else {
            continue;
        };
        let want =
            shrink::Failing::from_signature(&failure.target, failure.stage, &failure.signature);
        match shrink::minimize(targets, group, case, profile, &want, args.shrink).await {
            Ok(shrunk) => print!(
                "{}",
                shrink::render(
                    r#gen::reproduce(&group.name).as_deref(),
                    (group, case),
                    &want,
                    &shrunk
                )
            ),
            Err(e) => println!("shrink: {e}"),
        }
        shown += 1;
    }
    let _ = Expect::Differential;
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> ExitCode {
    let outcome = match args() {
        Ok(args) => run(args).await,
        Err(e) => Err(e),
    };
    match outcome {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("difftest: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;
    use crate::mysql_sandbox::fake::{Fake, ID_A};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const ARMED: Ambient = Ambient {
        oracle: false,
        oracle_disposable: false,
        mysql_disposable: true,
        legacy_mysql_endpoint: false,
    };
    const ORACLE_ARMED: Ambient = Ambient {
        oracle: false,
        oracle_disposable: true,
        mysql_disposable: false,
        legacy_mysql_endpoint: false,
    };

    fn parse(argv: &[&str], ambient: Ambient) -> Result<Args, String> {
        parse_args(argv.iter().map(|s| s.to_string()), ambient)
    }

    /// A real, absolute jar path (the file need only exist).
    fn jar() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ojdbc11.jar");
        std::fs::write(&path, b"x").unwrap();
        let text = path.display().to_string();
        (dir, text)
    }

    /// Resolve and build with a counting backend factory: configuration errors
    /// and offline runs must never ask for a backend.
    async fn start(argv: &[&str], ambient: Ambient) -> (Result<Built, String>, usize) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let fake = Fake::new(ID_A, 40001);
        let built = match parse(argv, ambient) {
            Ok(args) => {
                targets(&args, &move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Box::new(fake.clone())
                })
                .await
            }
            Err(e) => Err(e),
        };
        (built, calls.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn rejected_configurations_never_reach_a_backend() {
        let legacy = Ambient {
            legacy_mysql_endpoint: true,
            ..ARMED
        };
        let unarmed = Ambient {
            mysql_disposable: false,
            ..ARMED
        };
        let bad: Vec<(&[&str], Ambient)> = vec![
            (
                &["--dialect", "mysql", "--managed-mysql", "mariadb:11.8"],
                unarmed,
            ),
            (
                &["--dialect", "mysql", "--managed-mysql", "mariadb:11.8"],
                legacy,
            ),
            (
                &["--dialect", "mysql", "--managed-mysql", "mariadb:latest"],
                ARMED,
            ),
            (
                &[
                    "--dialect",
                    "mysql",
                    "--managed-mysql",
                    "mariadb:11.8",
                    "--managed-mysql",
                    "mariadb:12.3",
                ],
                ARMED,
            ),
            (&["--managed-mysql", "mariadb:11.8"], ARMED),
            (
                &["--managed-mysql", "mariadb:11.8", "--dialect", "oracle"],
                ARMED,
            ),
            (&["--dialect", "mysql", "--targets", "mysql,mariadb"], ARMED),
            (
                &["--dialect", "mysql", "--targets", "mysql,mariadb"],
                legacy,
            ),
            (
                &["--targets", "mysql,mysql-reference", "--dialect", "mysql"],
                ARMED,
            ),
            (
                &[
                    "--dialect",
                    "mysql",
                    "--targets",
                    "mariadb,mysql-reference",
                    "--managed-mysql",
                    "mariadb:11.8",
                ],
                ARMED,
            ),
            (
                &[
                    "--dialect",
                    "mysql",
                    "--targets",
                    "mysql-reference",
                    "--managed-mysql",
                    "mariadb:11.8",
                ],
                ARMED,
            ),
            (&["--dialect", "mysql", "--targets", "mysql,mysql"], ARMED),
            (&["--dialect", "mysql", "--targets", "mysql,tns"], ARMED),
            (&["--targets", "memory,mysql-wire"], ARMED),
            (&["--targets", "mariadb"], ARMED),
            (&["--dialect", "mysql", "--dialect", "mysql"], ARMED),
            // An Oracle image on the MySQL flag and the reverse.
            (
                &[
                    "--dialect",
                    "mysql",
                    "--managed-mysql",
                    "gvenzl/oracle-free:23",
                ],
                ARMED,
            ),
            (
                &[
                    "--dialect",
                    "mysql",
                    "--managed-oracle",
                    "gvenzl/oracle-free:23",
                ],
                ARMED,
            ),
            // Two owned references in one run.
            (
                &[
                    "--dialect",
                    "mysql",
                    "--managed-mysql",
                    "mysql:8.4",
                    "--managed-oracle",
                    "gvenzl/oracle-free:23",
                ],
                ARMED,
            ),
            // An unknown variant, and an unavailable one named outright.
            (&["--variants", "memory-nonsense"], ARMED),
            (&["--variants", "tns-jdbc"], ARMED),
            (&["--require-reference"], ARMED),
            (&["--require-targets", "redb", "--targets", "memory"], ARMED),
            (&["--targets", "oracle"], ARMED),
        ];
        for (argv, ambient) in bad {
            let (built, backends) = start(argv, ambient).await;
            assert!(built.is_err(), "{argv:?} must be rejected");
            assert_eq!(backends, 0, "{argv:?}: a backend was requested");
        }
    }

    #[tokio::test]
    async fn oracle_owned_references_need_intent_a_jar_and_no_existing_server() {
        let (_dir, jar) = jar();
        let ok = [
            "--managed-oracle",
            "gvenzl/oracle-free:23",
            "--ojdbc-jar",
            jar.as_str(),
        ];
        assert!(
            parse(&ok, Ambient::default())
                .unwrap_err()
                .contains("TRIXDB_ORACLE_DISPOSABLE=1")
        );
        assert!(
            parse(&["--managed-oracle", "gvenzl/oracle-free:23"], ORACLE_ARMED)
                .unwrap_err()
                .contains("--ojdbc-jar")
        );
        let existing = Ambient {
            oracle: true,
            ..ORACLE_ARMED
        };
        assert!(
            parse(&ok, existing)
                .unwrap_err()
                .contains("one real reference")
        );
        assert!(
            parse(
                &[
                    "--managed-oracle",
                    "gvenzl/oracle-free:23",
                    "--ojdbc-jar",
                    "relative.jar"
                ],
                ORACLE_ARMED
            )
            .unwrap_err()
            .contains("absolute")
        );
        // The environment alone never selects an external reference without the jar and intent.
        let external = Ambient {
            oracle: true,
            ..Ambient::default()
        };
        assert!(
            parse(&["--targets", "oracle"], external)
                .unwrap_err()
                .contains("DISPOSABLE")
        );
        let a = parse(&ok, ORACLE_ARMED).unwrap();
        assert_eq!(a.targets.last().unwrap(), "oracle");
        assert!(
            a.targets.contains(&"tns-jdbc".to_string()),
            "the jar enables the JDBC target by default"
        );
        // Both Oracle product lines are accepted.
        for image in [
            "gvenzl/oracle-xe:11",
            "gvenzl/oracle-xe:11-full",
            "gvenzl/oracle-free:23",
            "gvenzl/oracle-free:23-slim",
            "gvenzl/oracle-free:23-slim-faststart",
        ] {
            assert!(
                parse(
                    &["--managed-oracle", image, "--ojdbc-jar", jar.as_str()],
                    ORACLE_ARMED
                )
                .is_ok(),
                "{image}"
            );
        }
    }

    #[test]
    fn actionable_messages() {
        let legacy = Ambient {
            legacy_mysql_endpoint: true,
            ..ARMED
        };
        let e = parse(
            &["--dialect", "mysql", "--managed-mysql", "mariadb:11.8"],
            legacy,
        )
        .err()
        .unwrap();
        assert!(
            e.contains("Unset them") && e.contains("--managed-mysql"),
            "{e}"
        );
        let e = parse(&["--dialect", "mysql", "--targets", "mariadb"], legacy)
            .err()
            .unwrap();
        assert!(e.contains("--managed-mysql IMAGE"), "{e}");
        let e = parse(
            &["--dialect", "mysql", "--managed-mysql", "mariadb:11.8"],
            Ambient::default(),
        )
        .err()
        .unwrap();
        assert!(e.contains("TRIXDB_MYSQL_DISPOSABLE=1"), "{e}");
    }

    #[tokio::test]
    async fn offline_mysql_targets_use_no_launcher() {
        // An ambient endpoint no longer selects anything.
        let legacy = Ambient {
            legacy_mysql_endpoint: true,
            ..ARMED
        };
        for ambient in [Ambient::default(), ARMED, legacy] {
            let (built, backends) = start(
                &["--dialect", "mysql", "--targets", "mysql,mysql-wire"],
                ambient,
            )
            .await;
            let (targets, lease) = built.unwrap();
            assert_eq!(backends, 0);
            assert!(lease.is_none() && targets.iter().all(|t| !t.is_reference()));
            let (built, backends) = start(&["--dialect", "mysql"], ambient).await;
            assert_eq!((built.unwrap().0.len(), backends), (2, 0));
        }
    }

    #[test]
    fn oracle_defaults_are_preserved() {
        let a = parse(&[], Ambient::default()).unwrap();
        assert_eq!(
            a.targets,
            ["memory", "memory-prepared", "memory-unopt", "redb", "tns"]
        );
        let (_dir, jar) = jar();
        let external = Ambient {
            oracle: true,
            oracle_disposable: true,
            ..Ambient::default()
        };
        let a = parse(&["--ojdbc-jar", &jar], external).unwrap();
        assert_eq!(&a.targets[5..], ["tns-jdbc", "oracle"]);
        assert!(a.corpus.ends_with("corpus") && !a.mysql && a.managed.is_none());
    }

    #[test]
    fn argument_order_is_immaterial() {
        let one = parse(
            &[
                "--dialect",
                "mysql",
                "--targets",
                "mysql-wire,mysql",
                "--filter",
                "x",
            ],
            ARMED,
        )
        .unwrap();
        let two = parse(
            &[
                "--filter",
                "x",
                "--targets",
                "mysql-wire,mysql",
                "--dialect",
                "mysql",
            ],
            ARMED,
        )
        .unwrap();
        assert_eq!((one.targets, one.corpus), (two.targets, two.corpus));
        let one = parse(
            &["--dialect", "mysql", "--managed-mysql", "mysql:8.4"],
            ARMED,
        )
        .unwrap();
        let two = parse(
            &["--managed-mysql", "mysql:8.4", "--dialect", "mysql"],
            ARMED,
        )
        .unwrap();
        assert_eq!(one.targets, ["mysql", "mysql-wire", "mysql-reference"]);
        assert_eq!(one.targets, two.targets);
        // The alias may be spelled out, once, if it matches the image.
        let three = parse(
            &[
                "--targets",
                "mysql-reference,mysql",
                "--dialect",
                "mysql",
                "--managed-mysql",
                "mysql:8.4",
            ],
            ARMED,
        )
        .unwrap();
        assert_eq!(three.targets, ["mysql-reference", "mysql"]);
    }

    #[tokio::test]
    async fn variants_are_selectable_by_name_and_group_in_both_dialects() {
        let a = parse(
            &["--variants", "memory-nocache,tns-fetch2"],
            Ambient::default(),
        )
        .unwrap();
        assert!(
            a.targets.contains(&"memory-nocache".to_string())
                && a.targets.contains(&"tns-fetch2".to_string())
        );
        let a = parse(
            &["--variants", "plan", "--targets", "memory"],
            Ambient::default(),
        )
        .unwrap();
        for want in [
            "memory-generic",
            "memory-fullscan",
            "memory-fulldecode",
            "memory-poison",
            "memory-index",
            "memory-nocache",
        ] {
            assert!(a.targets.iter().any(|t| t == want), "{want}");
        }
        // Group `all` without the jar reports what it cannot run.
        let a = parse(&["--variants", "all"], Ambient::default()).unwrap();
        assert!(
            a.unavailable.iter().any(|u| u.name == "tns-jdbc")
                && !a.targets.iter().any(|t| t.contains("jdbc"))
        );
        let a = parse(&["--dialect", "mysql", "--variants", "all"], ARMED).unwrap();
        assert!(a.unavailable.iter().any(|u| u.name == "mysql-wire-fetch2"));
        // Every selectable offline variant of both dialects builds a target of its own name.
        for (argv, ambient) in [
            (vec!["--variants", "all"], Ambient::default()),
            (vec!["--dialect", "mysql", "--variants", "all"], ARMED),
        ] {
            let wanted = parse(&argv, ambient).unwrap().targets;
            let (built, backends) = start(&argv, ambient).await;
            let built: Vec<String> = built
                .unwrap()
                .0
                .iter()
                .map(|t| t.name().to_string())
                .collect();
            assert_eq!(backends, 0);
            for n in &wanted {
                assert!(built.contains(n), "{n} was not built");
            }
            assert_eq!(built.len(), wanted.len());
        }
    }

    #[tokio::test]
    async fn managed_run_names_three_targets_and_cleans_up() {
        let fake = Fake::new(ID_A, 40001);
        let args = parse(
            &["--dialect", "mysql", "--managed-mysql", "mariadb:11.8"],
            ARMED,
        )
        .unwrap();
        let handle = fake.clone();
        // The fake serves nothing on its port: the settings probe cannot
        // connect, and the owned container is removed again.
        let err = targets(&args, &move || Box::new(handle.clone()))
            .await
            .err()
            .unwrap();
        assert!(err.contains("removed"), "{err}");
        assert_eq!(fake.with(|s| s.removed.clone()), [ID_A]);
    }

    #[tokio::test]
    async fn failed_launch_removes_only_the_created_container() {
        let fake = Fake::new(ID_A, 40001);
        fake.with(|s| s.fail = vec!["start"]);
        let args = parse(
            &["--dialect", "mysql", "--managed-mysql", "mariadb:11.8"],
            ARMED,
        )
        .unwrap();
        let handle = fake.clone();
        let err = targets(&args, &move || Box::new(handle.clone()))
            .await
            .err()
            .unwrap();
        assert!(err.contains("start") && err.contains("removed"), "{err}");
        assert_eq!(fake.with(|s| s.removed.clone()), [ID_A]);
    }

    #[test]
    fn requirements_and_coverage_flags_parse() {
        let a = parse(
            &[
                "--require-reference",
                "--managed-mysql",
                "mysql:8.4",
                "--dialect",
                "mysql",
                "--require-targets",
                "mysql",
            ],
            ARMED,
        )
        .unwrap();
        assert!(a.require_reference && a.require_targets == ["mysql"]);
        let a = parse(&["--coverage", "/x/CASES.md"], Ambient::default()).unwrap();
        assert_eq!(a.coverage.unwrap().to_str(), Some("/x/CASES.md"));
        let a = parse(&["--shrink", "50", "--generate", "3"], Ambient::default()).unwrap();
        assert_eq!((a.shrink, a.generate), (50, vec![(3, false)]));
    }
}

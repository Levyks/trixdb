//! `difftest`: run the corpus on Oracle and TrixDB and fail on any difference.
//!
//! Exit status: 0 clean, 1 mismatches (or, with `--ledger`, a failure set that
//! differs from the ledger), 2 the harness itself could not run.

mod case;
mod r#gen;
pub mod matrix;
mod mysql;
mod mysql_sandbox;
mod oracle;
mod run;
mod target;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::ExitCode;

use crate::case::{Case, Group};
use crate::mysql_sandbox::{Backend, DockerBackend, Image, Lessee, combine};
use crate::oracle::Oracle;
use crate::target::{Memory, Redb, Style, Target, Tns};

const USAGE: &str = "difftest [options]
  --targets LIST   memory,memory-prepared,memory-unopt,redb,tns,tns-jdbc,oracle
                   (default: the first five, plus oracle when TRIXDB_ORACLE is set)
                   with --dialect mysql: mysql,mysql-wire,mariadb|mysql-reference
  --dialect NAME   oracle (default) or mysql
  --managed-mysql IMAGE
                   mysql dialect only: launch, own and remove a disposable local
                   reference container from IMAGE (mariadb:11.8, mariadb:11.8.9,
                   mariadb:12.3, mysql:8.4; never pulled) and compare against it.
                   Needs TRIXDB_MYSQL_DISPOSABLE=1. The reference is never an
                   existing server: TRIXDB_MYSQL and TRIXDB_MYSQL_ADMIN are refused.
  --corpus DIR     case files (default: the crate's corpus/)
  --filter TEXT    only cases whose group::name contains TEXT
  --ledger FILE    known failures; fail only when the failure set differs
  --write-ledger FILE
  --generate SEED  run generated workloads instead of the corpus
  --holdout SEED   the held-out generated set
  --count N        cases per generated set (default 200)
Oracle: TRIXDB_ORACLE=host:port/service, TRIXDB_ORACLE_ADMIN=user/password,
        TRIXDB_ORACLE_DISPOSABLE=1 (user CORPUS is dropped and recreated);
        needs `java` on PATH and a JDBC jar (TRIXDB_OJDBC_JAR)";

struct Args {
    targets: Vec<String>,
    corpus: PathBuf,
    filter: String,
    ledger: Option<PathBuf>,
    write_ledger: Option<PathBuf>,
    generate: Vec<(u64, bool)>,
    count: usize,
    mysql: bool,
    /// The owned reference to launch; `None` keeps every run offline.
    managed: Option<Image>,
}

/// Environment facts consulted while resolving options. Injected so the
/// resolution is a pure function and testable without touching the process.
#[derive(Clone, Copy, Default)]
struct Ambient {
    oracle: bool,
    mysql_disposable: bool,
    legacy_mysql_endpoint: bool,
}

impl Ambient {
    fn from_process() -> Self {
        let set = |name: &str| std::env::var_os(name).is_some();
        Self {
            oracle: set("TRIXDB_ORACLE"),
            mysql_disposable: std::env::var("TRIXDB_MYSQL_DISPOSABLE").as_deref() == Ok("1"),
            legacy_mysql_endpoint: set("TRIXDB_MYSQL") || set("TRIXDB_MYSQL_ADMIN"),
        }
    }
}

const REFERENCE_ALIASES: [&str; 2] = ["mariadb", "mysql-reference"];
const ORACLE_ONLY: [&str; 3] = ["tns", "tns-jdbc", "oracle"];
const MYSQL_ONLY: [&str; 4] = ["mysql", "mysql-wire", "mariadb", "mysql-reference"];

fn args() -> Result<Args, String> {
    let out = parse_args(std::env::args().skip(1), Ambient::from_process())?;
    if out.mysql {
        target::set_mysql(true);
    }
    Ok(out)
}

/// Collect every option first, then resolve: argument order is immaterial.
fn parse_args(argv: impl IntoIterator<Item = String>, ambient: Ambient) -> Result<Args, String> {
    let mut targets: Option<Vec<String>> = None;
    let mut corpus: Option<PathBuf> = None;
    let mut dialect: Option<String> = None;
    let mut managed: Vec<String> = Vec::new();
    let mut out = Args {
        targets: Vec::new(),
        corpus: PathBuf::new(),
        filter: String::new(),
        ledger: None,
        write_ledger: None,
        generate: Vec::new(),
        count: 200,
        mysql: false,
        managed: None,
    };
    let mut it = argv.into_iter();
    while let Some(flag) = it.next() {
        if flag == "--help" {
            return Err(USAGE.into());
        }
        let value = it.next().ok_or(format!("{flag} needs a value\n{USAGE}"))?;
        let seed = || value.parse().map_err(|_| format!("bad seed `{value}`"));
        match flag.as_str() {
            "--targets" => {
                if targets.replace(value.split(',').map(str::to_string).collect()).is_some() {
                    return Err("--targets given twice".into());
                }
            }
            "--corpus" => corpus = Some(value.into()),
            "--dialect" => {
                if dialect.replace(value).is_some() {
                    return Err("--dialect given twice".into());
                }
            }
            "--managed-mysql" => managed.push(value),
            "--filter" => out.filter = value,
            "--ledger" => out.ledger = Some(value.into()),
            "--write-ledger" => out.write_ledger = Some(value.into()),
            "--generate" => out.generate.push((seed()?, false)),
            "--holdout" => out.generate.push((seed()?, true)),
            "--count" => out.count = value.parse().map_err(|_| "bad count".to_string())?,
            _ => return Err(format!("unknown option {flag}\n{USAGE}")),
        }
    }
    out.mysql = match dialect.as_deref() {
        None | Some("oracle") => false,
        Some("mysql") => true,
        Some(other) => return Err(format!("unknown dialect `{other}`")),
    };
    if managed.len() > 1 {
        return Err("--managed-mysql given twice: one owned reference per run".into());
    }
    if let Some(image) = managed.pop() {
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
            return Err("TRIXDB_MYSQL / TRIXDB_MYSQL_ADMIN are no longer accepted: the reference is \
                        always a fresh container owned by this run, never an existing server. \
                        Unset them and use --managed-mysql IMAGE"
                .into());
        }
        out.managed = Some(Image::parse(&image)?);
    }
    let mut names = targets.unwrap_or_else(|| {
        let defaults: &[&str] = if out.mysql {
            &["mysql", "mysql-wire"]
        } else if ambient.oracle {
            &["memory", "memory-prepared", "memory-unopt", "redb", "tns", "tns-jdbc", "oracle"]
        } else {
            &["memory", "memory-prepared", "memory-unopt", "redb", "tns"]
        };
        defaults.iter().map(|s| s.to_string()).collect()
    });
    let mut seen = BTreeSet::new();
    for name in &names {
        if !seen.insert(name.as_str()) {
            return Err(format!("duplicate target `{name}`"));
        }
        let (own, other) = if out.mysql { (&MYSQL_ONLY[..], &ORACLE_ONLY[..]) } else { (&ORACLE_ONLY[..], &MYSQL_ONLY[..]) };
        if other.contains(&name.as_str()) && !own.contains(&name.as_str()) {
            return Err(format!(
                "target `{name}` does not belong to the {} dialect",
                if out.mysql { "mysql" } else { "oracle" }
            ));
        }
    }
    let aliases: Vec<&String> = names.iter().filter(|n| REFERENCE_ALIASES.contains(&n.as_str())).collect();
    match (&out.managed, aliases.as_slice()) {
        (_, [_, _, ..]) => return Err("conflicting reference targets: mariadb and mysql-reference".into()),
        (None, [alias]) => {
            return Err(format!(
                "target `{alias}` needs an owned reference: pass --managed-mysql IMAGE \
                 (an address or environment variable cannot select one)"
            ));
        }
        (Some(image), [alias]) if alias.as_str() != image.target_name() => {
            return Err(format!(
                "target `{alias}` conflicts with --managed-mysql {}, which is `{}`",
                image.reference(),
                image.target_name()
            ));
        }
        (Some(image), []) => names.push(image.target_name().to_string()),
        _ => {}
    }
    out.targets = names;
    out.corpus = corpus.unwrap_or_else(|| {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("corpus");
        if out.mysql { base.join("mysql") } else { base }
    });
    Ok(out)
}

type Built = (Vec<Box<dyn Target>>, Option<Lessee>);

async fn targets(args: &Args, backend: &dyn Fn() -> Box<dyn Backend>) -> Result<Built, String> {
    let mut out: Vec<Box<dyn Target>> = Vec::new();
    let mut lease = None;
    for name in &args.targets {
        out.push(match name.as_str() {
            "memory" => Box::new(Memory::new(name, Style::Text)),
            "memory-prepared" => Box::new(Memory::new(name, Style::Prepared)),
            "memory-unopt" => Box::new(Memory::new(name, Style::Unoptimized)),
            "redb" => Box::new(Redb::new()),
            "tns" => Box::new(Tns::new()),
            "tns-jdbc" => Box::new(oracle::TnsJdbc::new()?),
            "mysql" => Box::new(Memory::new(name, Style::Text)),
            "mysql-wire" => Box::new(mysql::MysqlWire::new()),
            // Launched below, after every offline target is built.
            alias if REFERENCE_ALIASES.contains(&alias) => continue,
            "oracle" => {
                if std::env::var("TRIXDB_ORACLE_DISPOSABLE").as_deref() != Ok("1") {
                    return Err(
                        "target oracle drops and recreates user CORPUS; set \
                         TRIXDB_ORACLE_DISPOSABLE=1 only for a throwaway server"
                            .into(),
                    );
                }
                let spec = std::env::var("TRIXDB_ORACLE")
                    .map_err(|_| "target oracle needs TRIXDB_ORACLE".to_string())?;
                let admin = std::env::var("TRIXDB_ORACLE_ADMIN")
                    .unwrap_or_else(|_| "system/oracle".into());
                Box::new(Oracle::new(&spec, &admin)?)
            }
            other => return Err(format!("unknown target `{other}`")),
        });
    }
    if args.targets.iter().any(|n| REFERENCE_ALIASES.contains(&n.as_str())) {
        let image = args.managed.clone().ok_or("reference target without an owned lease")?;
        let (reference, handle) = mysql::Reference::launch(backend(), image).await?;
        out.push(Box::new(reference));
        lease = Some(handle);
    }
    // The reference runs first so the others are judged against it.
    out.sort_by_key(|t| !t.is_reference());
    Ok((out, lease))
}

fn read_ledger(path: &PathBuf) -> Result<BTreeSet<String>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(text
        .lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// Build the targets, compare, then always release what this run owns.
async fn run(args: Args) -> Result<bool, String> {
    let (mut built, lease) = targets(&args, &|| Box::new(DockerBackend)).await?;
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

async fn compare(args: &Args, targets: &mut [Box<dyn Target>]) -> Result<bool, String> {
    if targets.is_empty() {
        return Err("no targets".into());
    }
    let has_oracle = targets.iter().any(|t| t.is_reference());
    let groups: Vec<Group> = if args.generate.is_empty() {
        case::load(&args.corpus)?
    } else {
        args.generate
            .iter()
            .map(|&(seed, holdout)| r#gen::generate(seed, args.count, holdout))
            .collect()
    };

    let mut failed = BTreeMap::new();
    let (mut ran, mut skipped) = (BTreeSet::new(), 0);
    for group in &groups {
        let cases: Vec<&Case> = group
            .cases
            .iter()
            .filter(|c| format!("{}::{}", group.name, c.name).contains(&args.filter))
            .filter(|c| {
                skipped += usize::from(c.skip);
                !c.skip
            })
            .collect();
        if cases.is_empty() {
            continue;
        }
        for report in run::run_group(targets, group, &cases).await? {
            ran.insert(report.id.clone());
            if !report.failures.is_empty() {
                println!("FAIL {}", report.id);
                for failure in &report.failures {
                    println!("    {failure}");
                }
                failed.insert(report.id, report.failures);
            }
        }
    }
    if ran.is_empty() {
        return Err("no case ran".into());
    }
    println!(
        "{} cases, {} passed, {} failed, {skipped} skipped; targets: {}",
        ran.len(),
        ran.len() - failed.len(),
        failed.len(),
        args.targets.join(","),
    );
    if !has_oracle {
        println!("oracle: UNVERIFIED (no reference server in this run)");
    }

    if let Some(path) = &args.write_ledger {
        let mut text = String::new();
        for (id, failures) in &failed {
            let why: String = failures[0].lines().next().unwrap_or("").chars().take(140).collect();
            text.push_str(&format!("{id}  # {why}\n"));
        }
        std::fs::write(path, text).map_err(|e| e.to_string())?;
    }
    let Some(path) = &args.ledger else {
        return Ok(failed.is_empty());
    };
    let known = read_ledger(path)?;
    // A ledger line names a case, covering every target, or `case@target`,
    // covering one: a gap in one client must not hide a regression in another.
    let target_of = |failure: &str| -> String {
        failure
            .strip_prefix('[')
            .and_then(|rest| rest.split_once(']'))
            .map_or_else(String::new, |(target, _)| target.to_string())
    };
    let mut unexpected = BTreeSet::new();
    for (id, failures) in &failed {
        for failure in failures {
            let key = format!("{id}@{}", target_of(failure));
            if !known.contains(id) && !known.contains(&key) {
                unexpected.insert(key);
            }
        }
    }
    let unexpected: Vec<String> = unexpected.into_iter().collect();
    let fixed: Vec<String> = known
        .iter()
        .filter(|entry| match entry.split_once('@') {
            Some((id, target)) => {
                ran.contains(id)
                    && !failed
                        .get(id)
                        .is_some_and(|f| f.iter().any(|f| target_of(f) == target))
            }
            None => ran.contains(*entry) && !failed.contains_key(*entry),
        })
        .cloned()
        .collect();
    // A ledger line that names no case is an omission, not a pass.
    let gone: Vec<_> = known
        .iter()
        .filter(|entry| {
            let id = entry.split_once('@').map_or(entry.as_str(), |(id, _)| id);
            args.filter.is_empty() && !ran.contains(id)
        })
        .cloned()
        .collect::<Vec<String>>();
    for (label, list) in [
        ("unexpected failure", &unexpected),
        ("unexpected pass", &fixed),
        ("ledger entry that did not run", &gone),
    ] {
        for id in list {
            println!("LEDGER {label}: {id}");
        }
    }
    Ok(unexpected.is_empty() && fixed.is_empty() && gone.is_empty())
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

    const ARMED: Ambient = Ambient { oracle: false, mysql_disposable: true, legacy_mysql_endpoint: false };

    fn parse(argv: &[&str], ambient: Ambient) -> Result<Args, String> {
        parse_args(argv.iter().map(|s| s.to_string()), ambient)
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
        let legacy = Ambient { legacy_mysql_endpoint: true, ..ARMED };
        let unarmed = Ambient { mysql_disposable: false, ..ARMED };
        let bad: Vec<(&[&str], Ambient)> = vec![
            (&["--dialect", "mysql", "--managed-mysql", "mariadb:11.8"], unarmed),
            (&["--dialect", "mysql", "--managed-mysql", "mariadb:11.8"], legacy),
            (&["--dialect", "mysql", "--managed-mysql", "mariadb:latest"], ARMED),
            (&["--dialect", "mysql", "--managed-mysql", "mariadb:11.8", "--managed-mysql", "mariadb:12.3"], ARMED),
            (&["--managed-mysql", "mariadb:11.8"], ARMED),
            (&["--managed-mysql", "mariadb:11.8", "--dialect", "oracle"], ARMED),
            (&["--dialect", "mysql", "--targets", "mysql,mariadb"], ARMED),
            (&["--dialect", "mysql", "--targets", "mysql,mariadb"], legacy),
            (&["--targets", "mysql,mysql-reference", "--dialect", "mysql"], ARMED),
            (&["--dialect", "mysql", "--targets", "mariadb,mysql-reference", "--managed-mysql", "mariadb:11.8"], ARMED),
            (&["--dialect", "mysql", "--targets", "mysql-reference", "--managed-mysql", "mariadb:11.8"], ARMED),
            (&["--dialect", "mysql", "--targets", "mysql,mysql"], ARMED),
            (&["--dialect", "mysql", "--targets", "mysql,tns"], ARMED),
            (&["--targets", "memory,mysql-wire"], ARMED),
            (&["--targets", "mariadb"], ARMED),
            (&["--dialect", "mysql", "--dialect", "mysql"], ARMED),
        ];
        for (argv, ambient) in bad {
            let (built, backends) = start(argv, ambient).await;
            assert!(built.is_err(), "{argv:?} must be rejected");
            assert_eq!(backends, 0, "{argv:?}: a backend was requested");
        }
    }

    #[test]
    fn actionable_messages() {
        let legacy = Ambient { legacy_mysql_endpoint: true, ..ARMED };
        let e = parse(&["--dialect", "mysql", "--managed-mysql", "mariadb:11.8"], legacy).err().unwrap();
        assert!(e.contains("Unset them") && e.contains("--managed-mysql"), "{e}");
        let e = parse(&["--dialect", "mysql", "--targets", "mariadb"], legacy).err().unwrap();
        assert!(e.contains("--managed-mysql IMAGE"), "{e}");
        let e = parse(&["--dialect", "mysql", "--managed-mysql", "mariadb:11.8"], Ambient::default()).err().unwrap();
        assert!(e.contains("TRIXDB_MYSQL_DISPOSABLE=1"), "{e}");
    }

    #[tokio::test]
    async fn offline_mysql_targets_use_no_launcher() {
        // An ambient endpoint no longer selects anything.
        let legacy = Ambient { legacy_mysql_endpoint: true, ..ARMED };
        for ambient in [Ambient::default(), ARMED, legacy] {
            let (built, backends) = start(&["--dialect", "mysql", "--targets", "mysql,mysql-wire"], ambient).await;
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
        assert_eq!(a.targets, ["memory", "memory-prepared", "memory-unopt", "redb", "tns"]);
        let a = parse(&[], Ambient { oracle: true, ..Ambient::default() }).unwrap();
        assert_eq!(&a.targets[5..], ["tns-jdbc", "oracle"]);
        assert!(a.corpus.ends_with("corpus") && !a.mysql && a.managed.is_none());
    }

    #[test]
    fn argument_order_is_immaterial() {
        let one = parse(&["--dialect", "mysql", "--targets", "mysql-wire,mysql", "--filter", "x"], ARMED).unwrap();
        let two = parse(&["--filter", "x", "--targets", "mysql-wire,mysql", "--dialect", "mysql"], ARMED).unwrap();
        assert_eq!((one.targets, one.corpus), (two.targets, two.corpus));
        let one = parse(&["--dialect", "mysql", "--managed-mysql", "mysql:8.4"], ARMED).unwrap();
        let two = parse(&["--managed-mysql", "mysql:8.4", "--dialect", "mysql"], ARMED).unwrap();
        assert_eq!(one.targets, ["mysql", "mysql-wire", "mysql-reference"]);
        assert_eq!(one.targets, two.targets);
        // The alias may be spelled out, once, if it matches the image.
        let three = parse(&["--targets", "mysql-reference,mysql", "--dialect", "mysql", "--managed-mysql", "mysql:8.4"], ARMED).unwrap();
        assert_eq!(three.targets, ["mysql-reference", "mysql"]);
    }

    #[tokio::test]
    async fn managed_run_names_three_targets_and_cleans_up() {
        let fake = Fake::new(ID_A, 40001);
        let args = parse(&["--dialect", "mysql", "--managed-mysql", "mariadb:11.8"], ARMED).unwrap();
        let handle = fake.clone();
        let (built, lease) = targets(&args, &move || Box::new(handle.clone())).await.unwrap();
        assert_eq!(built.iter().map(|t| t.name().to_string()).collect::<Vec<_>>(), ["mariadb", "mysql", "mysql-wire"]);
        assert!(built[0].is_reference());
        drop(built);
        lease.unwrap().cleanup().await.unwrap();
        assert_eq!(fake.with(|s| s.removed.clone()), [ID_A]);
    }

    #[tokio::test]
    async fn reference_prepare_group_administers_nothing_and_env_uses_only_fixtures() {
        use crate::mysql_sandbox::{AdminOp, FixtureDb};
        let fake = Fake::new(ID_A, 1); // nothing listens on port 1: connecting fails cleanly
        let args = parse(&["--dialect", "mysql", "--managed-mysql", "mariadb:11.8"], ARMED).unwrap();
        let handle = fake.clone();
        let (mut built, lease) = targets(&args, &move || Box::new(handle.clone())).await.unwrap();
        let launch_ops = fake.ops().len();
        // Two groups with different seeds, each followed by two cases.
        built[0].prepare_group("g1", &["CREATE TABLE t (a INT)".to_string()]).await.unwrap();
        assert_eq!(fake.ops().len(), launch_ops, "prepare_group must not administer");
        for _ in 0..2 {
            assert!(built[0].env(true).await.is_err());
        }
        let before_g2 = fake.ops().len();
        built[0].prepare_group("g2", &["CREATE TABLE u (b INT)".to_string()]).await.unwrap();
        assert_eq!(fake.ops().len(), before_g2, "a second group must not administer");
        for _ in 0..2 {
            assert!(built[0].env(true).await.is_err());
        }
        // Four cases over two groups. The first case creates `corpus`; each
        // later case drops and recreates it. Every case drops `extra`. These
        // are the only statements, in this order: no enumeration, no catalog
        // strings.
        use AdminOp::*;
        use FixtureDb::*;
        let ops = fake.ops()[launch_ops..].to_vec();
        let later = [DropFixture(Corpus), CreateFixture(Corpus), DropFixture(Extra)];
        let mut expected = vec![CreateFixture(Corpus), DropFixture(Extra)];
        for _ in 0..3 {
            expected.extend(later.clone());
        }
        assert_eq!(ops, expected);
        drop(built);
        lease.unwrap().cleanup().await.unwrap();
    }

    #[tokio::test]
    async fn failed_launch_removes_only_the_created_container() {
        let fake = Fake::new(ID_A, 40001);
        fake.with(|s| s.fail = vec!["start"]);
        let args = parse(&["--dialect", "mysql", "--managed-mysql", "mariadb:11.8"], ARMED).unwrap();
        let handle = fake.clone();
        let err = targets(&args, &move || Box::new(handle.clone())).await.err().unwrap();
        assert!(err.contains("start") && err.contains("removed"), "{err}");
        assert_eq!(fake.with(|s| s.removed.clone()), [ID_A]);
    }
}

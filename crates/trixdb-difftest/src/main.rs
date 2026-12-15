//! `difftest`: run the corpus on Oracle and TrixDB and fail on any difference.
//!
//! Exit status: 0 clean, 1 mismatches (or, with `--ledger`, a failure set that
//! differs from the ledger), 2 the harness itself could not run.

mod case;
mod r#gen;
mod mysql;
mod oracle;
mod run;
mod target;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::ExitCode;

use crate::case::{Case, Group};
use crate::oracle::Oracle;
use crate::target::{Memory, Redb, Style, Target, Tns};

const USAGE: &str = "difftest [options]
  --targets LIST   memory,memory-prepared,memory-unopt,redb,tns,oracle
                   (default: the first five, plus oracle when TRIXDB_ORACLE is set)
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
}

fn args() -> Result<Args, String> {
    let mut targets = vec![
        "memory",
        "memory-prepared",
        "memory-unopt",
        "redb",
        "tns",
    ];
    if std::env::var_os("TRIXDB_ORACLE").is_some() {
        targets.push("oracle");
    }
    let mut out = Args {
        targets: targets.iter().map(|s| s.to_string()).collect(),
        corpus: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("corpus"),
        filter: String::new(),
        ledger: None,
        write_ledger: None,
        generate: Vec::new(),
        count: 200,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        if flag == "--help" {
            return Err(USAGE.into());
        }
        let value = it.next().ok_or(format!("{flag} needs a value\n{USAGE}"))?;
        let seed = || value.parse().map_err(|_| format!("bad seed `{value}`"));
        match flag.as_str() {
            "--targets" => out.targets = value.split(',').map(str::to_string).collect(),
            "--corpus" => out.corpus = value.into(),
            "--dialect" => match value.as_str() {
                "mysql" => {
                    target::set_mysql(true);
                    out.corpus = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("corpus/mysql");
                    out.targets = vec!["mysql".into(), "mysql-wire".into()];
                    if std::env::var_os("TRIXDB_MYSQL").is_some() {
                        out.targets.push("mariadb".into());
                    }
                }
                "oracle" => {}
                other => return Err(format!("unknown dialect `{other}`")),
            },
            "--filter" => out.filter = value,
            "--ledger" => out.ledger = Some(value.into()),
            "--write-ledger" => out.write_ledger = Some(value.into()),
            "--generate" => out.generate.push((seed()?, false)),
            "--holdout" => out.generate.push((seed()?, true)),
            "--count" => out.count = value.parse().map_err(|_| "bad count".to_string())?,
            _ => return Err(format!("unknown option {flag}\n{USAGE}")),
        }
    }
    Ok(out)
}

fn targets(names: &[String]) -> Result<Vec<Box<dyn Target>>, String> {
    let mut out: Vec<Box<dyn Target>> = Vec::new();
    for name in names {
        out.push(match name.as_str() {
            "memory" => Box::new(Memory::new(name, Style::Text)),
            "memory-prepared" => Box::new(Memory::new(name, Style::Prepared)),
            "memory-unopt" => Box::new(Memory::new(name, Style::Unoptimized)),
            "redb" => Box::new(Redb::new()),
            "tns" => Box::new(Tns::new()),
            "mysql" => Box::new(Memory::new(name, Style::Text)),
            "mysql-wire" => Box::new(mysql::MysqlWire::new()),
            "mariadb" | "mysql-reference" => {
                if std::env::var("TRIXDB_MYSQL_DISPOSABLE").as_deref() != Ok("1") {
                    return Err(
                        "target mariadb drops and recreates database corpus; set \
                         TRIXDB_MYSQL_DISPOSABLE=1 only for a throwaway server"
                            .into(),
                    );
                }
                let address = std::env::var("TRIXDB_MYSQL")
                    .map_err(|_| "target mariadb needs TRIXDB_MYSQL=host:port".to_string())?;
                let admin = std::env::var("TRIXDB_MYSQL_ADMIN").unwrap_or_else(|_| "root/root".into());
                Box::new(mysql::Reference::new(&address, &admin)?)
            }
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
    // The reference runs first so the others are judged against it.
    out.sort_by_key(|t| !t.is_reference());
    Ok(out)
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

async fn run(args: Args) -> Result<bool, String> {
    let mut targets = targets(&args.targets)?;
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
        for report in run::run_group(&mut targets, group, &cases).await? {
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
    let unexpected: Vec<_> = failed.keys().filter(|id| !known.contains(*id)).collect();
    let fixed: Vec<_> = known
        .iter()
        .filter(|id| ran.contains(*id) && !failed.contains_key(*id))
        .collect();
    // A ledger line that names no case is an omission, not a pass.
    let gone: Vec<_> = known
        .iter()
        .filter(|id| args.filter.is_empty() && !ran.contains(*id))
        .collect();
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

//! Paired baseline/candidate runs and their comparison.
//!
//! ```text
//! g07_compare run --baseline BIN --candidate BIN --pairs N --out-dir DIR [-- LAYER_BASELINE_ARGS...]
//! g07_compare compare --dir DIR [--json OUT.json] [--exploratory] [--fail-on-regression]
//! g07_compare validate REPORT.json...
//! ```
//!
//! `run` alternates which build goes first (pair 0 baseline first, pair 1
//! candidate first, ...), runs each with `--out DIR/pair-NN-ROLE.json`, and
//! never overwrites an existing file. Exit codes: 0 ok, 2 missing / corrupt /
//! schema / checksum / incomparable input, 3 fewer than 5 pairs, 10 credible
//! regression with --fail-on-regression, 64 usage.

use std::path::PathBuf;
use std::process::{Command, ExitCode};

use g07::compare::*;

fn usage(message: &str) -> ExitCode {
    eprintln!("error: {}", CompareError::Usage(message.into()));
    ExitCode::from(64)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().cloned() else {
        return usage("subcommand required: run | compare | validate");
    };
    let rest = &args[1..];
    match cmd.as_str() {
        "validate" => {
            if rest.is_empty() {
                return usage("validate needs at least one report path");
            }
            let mut code = 0u8;
            for path in rest {
                match load_report(&PathBuf::from(path)) {
                    Ok(r) => println!(
                        "ok: {path} ({} samples, schema {})",
                        r.samples.len(),
                        r.schema_version
                    ),
                    Err(e) => {
                        eprintln!("error: {e}");
                        code = e.exit_code() as u8;
                    }
                }
            }
            ExitCode::from(code)
        }
        "compare" => {
            let (mut dir, mut json, mut exploratory, mut fail) = (None, None, false, false);
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--dir" => dir = it.next().cloned(),
                    "--json" => json = it.next().cloned(),
                    "--exploratory" => exploratory = true,
                    "--fail-on-regression" => fail = true,
                    other => return usage(&format!("unknown argument {other}")),
                }
            }
            let Some(dir) = dir else {
                return usage("compare needs --dir");
            };
            let result =
                load_pairs(&PathBuf::from(&dir)).and_then(|pairs| compare(&pairs, exploratory));
            match result {
                Ok(c) => {
                    print!("{}", render(&c));
                    if let Some(path) = json {
                        if std::path::Path::new(&path).exists() {
                            eprintln!("error: refusing to overwrite {path}");
                            return ExitCode::from(64);
                        }
                        std::fs::write(&path, serde_json::to_string_pretty(&c).unwrap())
                            .expect("write comparison json");
                    }
                    if fail && !c.credible_regressions.is_empty() {
                        ExitCode::from(10)
                    } else {
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::from(e.exit_code() as u8)
                }
            }
        }
        "run" => {
            let (mut base, mut cand, mut pairs, mut out) = (None, None, 5usize, None);
            let mut passthrough = Vec::new();
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--baseline" => base = it.next().cloned(),
                    "--candidate" => cand = it.next().cloned(),
                    "--pairs" => pairs = it.next().and_then(|v| v.parse().ok()).unwrap_or(0),
                    "--out-dir" => out = it.next().cloned(),
                    "--" => {
                        passthrough.extend(it.by_ref().cloned());
                    }
                    other => return usage(&format!("unknown argument {other}")),
                }
            }
            let (Some(base), Some(cand), Some(out)) = (base, cand, out) else {
                return usage("run needs --baseline, --candidate and --out-dir");
            };
            if pairs == 0 {
                return usage("--pairs must be a positive integer");
            }
            let out = PathBuf::from(out);
            std::fs::create_dir_all(&out).expect("create out dir");
            for i in 0..pairs {
                let order = if i % 2 == 0 {
                    ["baseline", "candidate"]
                } else {
                    ["candidate", "baseline"]
                };
                for (position, role) in order.iter().enumerate() {
                    let file = out.join(format!("pair-{i:02}-{role}.json"));
                    if file.exists() {
                        eprintln!(
                            "error: {} exists; refusing to overwrite results",
                            file.display()
                        );
                        return ExitCode::from(64);
                    }
                    let bin = if *role == "baseline" { &base } else { &cand };
                    eprintln!("pair {i} position {position}: {role} -> {}", file.display());
                    let status = Command::new(bin)
                        .args(&passthrough)
                        .arg("--out")
                        .arg(&file)
                        .arg("--pair-index")
                        .arg(i.to_string())
                        .arg("--role")
                        .arg(role)
                        .arg("--order")
                        .arg(position.to_string())
                        .status();
                    match status {
                        Ok(s) if s.success() => {}
                        Ok(s) => {
                            eprintln!("error: {role} run of pair {i} exited with {s}");
                            return ExitCode::from(2);
                        }
                        Err(e) => {
                            eprintln!("error: cannot start {bin}: {e}");
                            return ExitCode::from(2);
                        }
                    }
                }
            }
            println!("wrote {pairs} pairs to {}", out.display());
            ExitCode::SUCCESS
        }
        other => usage(&format!("unknown subcommand {other}")),
    }
}

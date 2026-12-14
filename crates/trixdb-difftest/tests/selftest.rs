//! Deliberate failures: the runner must exit nonzero for every kind of
//! mismatch, omission and harness error, and zero only for a clean run.

use std::process::Command;

fn run(corpus: &str, extra: &[&str]) -> (i32, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("probe.sql"), corpus).expect("write corpus");
    let ledger = dir.path().join("ledger.txt");
    let mut args = vec![
        "--corpus".to_string(),
        dir.path().display().to_string(),
        "--targets".into(),
        "memory,redb,tns".into(),
    ];
    for a in extra {
        match a.strip_prefix("ledger:") {
            Some(text) => {
                std::fs::write(&ledger, text).expect("write ledger");
                args.push("--ledger".into());
                args.push(ledger.display().to_string());
            }
            None => args.push((*a).to_string()),
        }
    }
    let out = Command::new(env!("CARGO_BIN_EXE_difftest"))
        .args(&args)
        .env_remove("TRIXDB_ORACLE")
        .output()
        .expect("run difftest");
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().unwrap_or(-1), text)
}

const GOOD: &str = "-- case: ok\nSELECT name FROM teams ORDER BY id\n-- expect:\nEngineering\nSales\nMarketing\n-- end\n";

#[test]
fn clean_run_exits_zero() {
    let (code, out) = run(GOOD, &[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("oracle: UNVERIFIED"), "{out}");
}

#[test]
fn every_kind_of_mismatch_exits_nonzero() {
    for (what, case) in [
        ("wrong value", "SELECT id FROM teams WHERE id = 1\n-- expect:\n2\n-- end"),
        ("missing row", "SELECT id FROM teams ORDER BY id\n-- expect:\n1\n2\n-- end"),
        ("lost duplicate", "SELECT 1 FROM teams\n-- expect:\n1\n-- end"),
        ("wrong order", "SELECT id FROM teams ORDER BY id\n-- expect:\n3\n2\n1\n-- end"),
        ("NULL vs value", "SELECT team_id FROM people WHERE id = 4\n-- expect:\n0\n-- end"),
        ("unexpected error", "SELECT nope FROM teams\n-- ok\n-- end"),
        ("missing error", "SELECT 1 FROM dual\n-- error: ORA-00942\n-- end"),
        ("wrong error code", "SELECT * FROM nope\n-- error: ORA-00001\n-- end"),
        ("row count", "UPDATE people SET team_id = 1\n-- rowcount: 1\n-- end"),
        ("failed setup", "-- setup: DROP TABLE nope\nSELECT 1 FROM dual\n-- ok\n-- end"),
        (
            "committed state",
            "UPDATE people SET team_id = 9 WHERE id = 1\n-- rowcount: 1\n-- verify: SELECT team_id FROM people WHERE id = 1 => 9\n-- end",
        ),
    ] {
        let (code, out) = run(&format!("-- case: bad\n{case}\n"), &[]);
        assert_eq!(code, 1, "{what}: {out}");
        assert!(out.contains("FAIL probe::bad"), "{what}: {out}");
    }
}

#[test]
fn harness_errors_and_omissions_exit_nonzero() {
    assert_eq!(run(GOOD, &["--filter", "no-such-case"]).0, 2);
    assert_eq!(run("-- case: x\nSELECT 1 FROM dual\n", &[]).0, 2);
    // Without a reference server, a fixture TrixDB cannot load is a mismatch.
    let (code, out) = run(&format!("-- fixture: CREATE NONSENSE\n{GOOD}"), &[]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("FAIL probe::ok"), "{out}");
}

#[test]
fn ledger_rejects_new_failures_stale_entries_and_fixed_cases() {
    let bad = "-- case: bad\nSELECT 1 FROM dual\n-- expect:\n2\n-- end\n";
    assert_eq!(run(bad, &["ledger:probe::bad  # known\n"]).0, 0);
    assert_eq!(run(bad, &["ledger:\n"]).0, 1);
    assert_eq!(run(GOOD, &["ledger:probe::ok\n"]).0, 1);
    assert_eq!(run(GOOD, &["ledger:probe::gone\n"]).0, 1);
}

#[test]
fn generated_and_held_out_workloads_are_deterministic() {
    let once = run(GOOD, &["--generate", "7", "--holdout", "7", "--count", "20"]);
    let twice = run(GOOD, &["--generate", "7", "--holdout", "7", "--count", "20"]);
    assert_eq!(once, twice);
}

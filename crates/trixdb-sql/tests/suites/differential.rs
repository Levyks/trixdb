//! Differential correctness suite: every statement script runs under the
//! stock engine, under each individual plan-control switch, under all
//! switches together, and â€” for generated tiny cases â€” under all 64 switch
//! combinations. Results must be identical in every run, and the execution
//! counters must prove that a requested alternative path actually executed.
//!
//! Runs require the non-default feature:
//!   cargo test -p trixdb-sql --features test-support --test differential

use crate::support;

use support::{Backend, Fixture, error_category, rows, rows_and_schema};
use trixdb_core::{ColumnMeta, Value};
use trixdb_sql::{PlanControls, Session};

/// Captured outcome of one statement. Errors compare by category, not
/// message text.
#[derive(Debug, Clone, PartialEq)]
enum Outcome {
    Rows {
        schema: Vec<ColumnMeta>,
        /// Canonical row encoding; sequence order for ORDER BY queries,
        /// sorted multiset order otherwise.
        rows: Vec<String>,
    },
    Affected(u64),
    Error(&'static str),
}

/// Canonical type-tagged encoding of a value: a type tag, a length and the
/// complete content, so `NULL`, `''`, integer 1, decimal 1.0 and varchar
/// '1' never collide.
fn canonical_value(value: &Value) -> String {
    match value {
        Value::Null => "N;".into(),
        Value::Bool(b) => format!("B{b};"),
        Value::Int64(v) => format!("I{v};"),
        Value::Decimal(v) => format!("D{v};"),
        Value::Float64(v) => format!("F{:e};", v),
        Value::Varchar(v) => format!("S{}:{};", v.len(), v),
        Value::Bytes(v) => format!("R{}:{:x?};", v.len(), v),
        Value::Timestamp(v) => format!("T{v};"),
    }
}

fn canonical_row(row: &[Value]) -> String {
    row.iter()
        .map(canonical_value)
        .collect::<Vec<_>>()
        .join("|")
}

async fn run_statement(session: &mut Session, sql: &str, ordered: bool) -> Outcome {
    match session.execute(sql, &[]).await {
        Ok(result) => match result.outcome {
            trixdb_sql::Outcome::Rows(_) => {
                let (schema, rows) = rows_and_schema(result).await;
                let mut encoded: Vec<String> = rows.iter().map(|row| canonical_row(row)).collect();
                if !ordered {
                    encoded.sort();
                }
                Outcome::Rows {
                    schema,
                    rows: encoded,
                }
            }
            other => Outcome::Affected(match other {
                trixdb_sql::prepared::Outcome::Mutation(mutation) => mutation.affected,
                trixdb_sql::prepared::Outcome::Command
                | trixdb_sql::prepared::Outcome::Plsql(_) => 0,
                trixdb_sql::prepared::Outcome::Rows(_) => unreachable!("rows handled above"),
            }),
        },
        Err(error) => Outcome::Error(error_category(&error)),
    }
}

struct Step {
    sql: String,
    /// True when the query carries a total ORDER BY (or otherwise produces a
    /// deterministic sequence), so rows compare in sequence order.
    ordered: bool,
}

impl Step {
    fn unordered(sql: impl Into<String>) -> Self {
        Self {
            sql: sql.into(),
            ordered: false,
        }
    }
    fn ordered(sql: impl Into<String>) -> Self {
        Self {
            sql: sql.into(),
            ordered: true,
        }
    }
}

struct Script {
    name: &'static str,
    steps: Vec<Step>,
    /// Tables exported as final per-table state after the script body.
    export_tables: Vec<String>,
}

async fn run_script(
    fixture: &mut Fixture,
    script: &Script,
    controls: PlanControls,
) -> (Vec<Outcome>, trixdb_sql::PlanStatsSnapshot) {
    fixture.alice.set_plan_controls(controls);
    fixture.alice.reset_plan_stats();
    let mut trace = Vec::new();
    for step in &script.steps {
        trace.push(run_statement(&mut fixture.alice, &step.sql, step.ordered).await);
    }
    for table in &script.export_tables {
        let export = format!("SELECT * FROM {table}");
        trace.push(run_statement(&mut fixture.alice, &export, false).await);
    }
    let stats = fixture.alice.plan_stats();
    (trace, stats)
}

// poison_decode is enabled in every mode of this harness: it is purely
// additive instrumentation that turns omitted-slot reads into visible
// sentinel values, so correct executions are unaffected while any usage
// analysis hole produces immediate divergence evidence.
const ALL_OFF: PlanControls = PlanControls {
    generic_only: false,
    full_decode: false,
    force_base_scan: false,
    disable_join_lookup: false,
    disable_cache: false,
    disable_pruning: false,
    poison_decode: true,
    force_merge_join: false,
};

fn single_switch(index: usize) -> PlanControls {
    let mut controls = ALL_OFF;
    match index {
        0 => controls.generic_only = true,
        1 => controls.full_decode = true,
        2 => controls.force_base_scan = true,
        3 => controls.disable_join_lookup = true,
        4 => controls.disable_cache = true,
        5 => controls.disable_pruning = true,
        _ => unreachable!(),
    }
    controls
}

const ALL_ON: PlanControls = PlanControls {
    generic_only: true,
    full_decode: true,
    force_base_scan: true,
    disable_join_lookup: true,
    disable_cache: true,
    disable_pruning: true,
    poison_decode: true,
    force_merge_join: false,
};

fn combination(bits: u32) -> PlanControls {
    PlanControls {
        generic_only: bits & 1 != 0,
        full_decode: bits & 2 != 0,
        force_base_scan: bits & 4 != 0,
        disable_join_lookup: bits & 8 != 0,
        disable_cache: bits & 16 != 0,
        disable_pruning: bits & 32 != 0,
        poison_decode: true,
        force_merge_join: false,
    }
}

fn switch_name(index: usize) -> &'static str {
    [
        "generic_only",
        "full_decode",
        "force_base_scan",
        "disable_join_lookup",
        "disable_cache",
        "disable_pruning",
    ][index]
}

/// Run the script under stock, every single switch and all switches. The
/// stock trace is the reference; every controlled trace must equal it, and
/// each switch must produce counter evidence that its alternative path
/// actually executed.
async fn differential_fixture(backend: Backend, script: &Script) {
    let mut fixture = Fixture::new(backend).await;
    let (reference, stock_stats) = run_script(&mut fixture, script, ALL_OFF).await;

    for switch in 0..6 {
        let mut fixture = Fixture::new(backend).await;
        let controls = single_switch(switch);
        let (trace, stats) = run_script(&mut fixture, script, controls).await;
        assert_eq!(
            trace,
            reference,
            "script {} diverged under switch {}",
            script.name,
            switch_name(switch)
        );
        assert_path_evidence(script, switch, stock_stats, stats);
    }

    let mut fixture = Fixture::new(backend).await;
    let (trace, _) = run_script(&mut fixture, script, ALL_ON).await;
    assert_eq!(
        trace, reference,
        "script {} diverged under all switches",
        script.name
    );
}

/// Evidence that a requested alternative actually executed. Scripts not
/// exercising a switch's path are exempt from its evidence.
fn assert_path_evidence(
    script: &Script,
    switch: usize,
    stock: trixdb_sql::PlanStatsSnapshot,
    controlled: trixdb_sql::PlanStatsSnapshot,
) {
    match switch_name(switch) {
        "generic_only" => {
            if stock.simple_selects > 0 {
                assert_eq!(
                    controlled.simple_selects, 0,
                    "{}: generic_only still used the simple fast path",
                    script.name
                );
                assert!(
                    controlled.generic_selects >= stock.simple_selects,
                    "{}: generic_only did not divert simple selects to the generic planner",
                    script.name
                );
            }
        }
        "full_decode" => {
            if stock.projected_row_decodes > 0 {
                assert_eq!(
                    controlled.projected_row_decodes, 0,
                    "{}: full_decode still decoded projected rows",
                    script.name
                );
                assert!(
                    controlled.full_row_decodes > 0,
                    "{}: full_decode produced no full decodes",
                    script.name
                );
            }
        }
        "force_base_scan" => {
            if stock.point_scans + stock.index_scans > 0 {
                assert_eq!(
                    controlled.point_scans, 0,
                    "{}: force_base_scan still used point lookups",
                    script.name
                );
                assert!(
                    controlled.full_scans > stock.full_scans,
                    "{}: force_base_scan did not increase full scans",
                    script.name
                );
            }
        }
        "disable_join_lookup" => {
            if stock.join_lookup_scans > 0 {
                assert_eq!(
                    controlled.join_lookup_scans, 0,
                    "{}: disable_join_lookup still used lookup scans",
                    script.name
                );
            }
        }
        "disable_cache" => {
            assert_eq!(
                controlled.parse_cache_hits, 0,
                "{}: disable_cache still hit the parse cache",
                script.name
            );
            assert_eq!(
                controlled.simple_plan_cache_hits, 0,
                "{}: disable_cache still hit the simple-plan cache",
                script.name
            );
        }
        "disable_pruning" => {
            if stock.partitions_pruned > 0 {
                assert_eq!(
                    controlled.partitions_pruned, 0,
                    "{}: disable_pruning still pruned partitions",
                    script.name
                );
            }
        }
        _ => unreachable!(),
    }
}

// ---------------------------------------------------------------------------
// Handwritten scripts
// ---------------------------------------------------------------------------

fn simple_select_script() -> Script {
    Script {
        name: "simple_select",
        steps: vec![
            Step::unordered(
                "CREATE TABLE diff_users (id INTEGER PRIMARY KEY, name VARCHAR2(50), balance NUMBER(10,2))",
            ),
            Step::unordered("INSERT INTO diff_users VALUES (1, 'alice', 100.50)"),
            Step::unordered("INSERT INTO diff_users VALUES (2, 'bob', 200.25)"),
            Step::unordered("INSERT INTO diff_users VALUES (3, NULL, 0)"),
            // Point lookup through the simple-plan fast path.
            Step::ordered("SELECT id, name FROM diff_users WHERE id = 1"),
            // Same text repeated: exercises the parse/plan caches.
            Step::ordered("SELECT id, name FROM diff_users WHERE id = 1"),
            Step::ordered("SELECT id, name FROM diff_users WHERE id = 2"),
            // Range scan with ORDER BY, still simple-plan eligible.
            Step::ordered("SELECT id, balance FROM diff_users WHERE id > 1 ORDER BY id"),
            Step::unordered("SELECT name FROM diff_users WHERE balance < 150"),
            // NULL filtering semantics: row 3 has NULL name and must not
            // appear in equality or inequality results.
            Step::unordered("SELECT id FROM diff_users WHERE name = 'alice'"),
            Step::unordered("SELECT id FROM diff_users WHERE name <> 'alice'"),
            Step::ordered("SELECT id FROM diff_users ORDER BY id"),
        ],
        export_tables: vec!["diff_users".into()],
    }
}

fn join_script() -> Script {
    Script {
        name: "join_lookup",
        steps: vec![
            Step::unordered(
                "CREATE TABLE diff_accounts (id INTEGER PRIMARY KEY, holder VARCHAR2(30))",
            ),
            Step::unordered(
                "CREATE TABLE diff_audit (account_id INTEGER, seq INTEGER, action VARCHAR2(10), PRIMARY KEY (account_id, seq))",
            ),
            Step::unordered("CREATE INDEX diff_audit_account ON diff_audit (account_id)"),
            Step::unordered("INSERT INTO diff_accounts VALUES (1, 'a')"),
            Step::unordered("INSERT INTO diff_accounts VALUES (2, 'b')"),
            Step::unordered("INSERT INTO diff_accounts VALUES (3, 'c')"),
            Step::unordered("INSERT INTO diff_audit VALUES (1, 1, 'open')"),
            Step::unordered("INSERT INTO diff_audit VALUES (1, 2, 'close')"),
            Step::unordered("INSERT INTO diff_audit VALUES (2, 1, 'open')"),
            // Selective outer input (two keys, within the 128-key limit):
            // nested-loop lookup territory.
            Step::ordered(
                "SELECT a.id, t.seq FROM diff_accounts a JOIN diff_audit t ON t.account_id = a.id WHERE a.id <= 2 ORDER BY a.id, t.seq",
            ),
            // NULL join keys never match.
            Step::unordered("INSERT INTO diff_accounts VALUES (NULL, 'null_holder')"),
            Step::ordered(
                "SELECT COUNT(*) FROM diff_accounts a JOIN diff_audit t ON t.account_id = a.id",
            ),
            Step::ordered(
                "SELECT a.id, COUNT(*) FROM diff_accounts a JOIN diff_audit t ON t.account_id = a.id GROUP BY a.id ORDER BY a.id",
            ),
        ],
        export_tables: vec!["diff_accounts".into(), "diff_audit".into()],
    }
}

fn error_semantics_script() -> Script {
    Script {
        name: "errors_and_constraints",
        steps: vec![
            Step::unordered("CREATE TABLE diff_kv (k NUMBER PRIMARY KEY, v NUMBER NOT NULL)"),
            Step::unordered("INSERT INTO diff_kv VALUES (1, 10)"),
            // Duplicate primary key: identical error category in every plan.
            Step::unordered("INSERT INTO diff_kv VALUES (1, 20)"),
            // NOT NULL violation.
            Step::unordered("INSERT INTO diff_kv VALUES (2, NULL)"),
            // Missing table.
            Step::unordered("SELECT * FROM no_such_table"),
            Step::ordered("SELECT k FROM diff_kv WHERE k = 1"),
            Step::unordered("UPDATE diff_kv SET v = 99 WHERE k = 1"),
            Step::ordered("SELECT k, v FROM diff_kv ORDER BY k"),
            Step::unordered("DELETE FROM diff_kv WHERE k = 1"),
            Step::ordered("SELECT COUNT(*) FROM diff_kv"),
        ],
        export_tables: vec!["diff_kv".into()],
    }
}

/// Partitioned scan with a pruning predicate: stock prunes all but one
/// partition; disable_pruning visits every partition but must return the
/// same rows.
fn pruning_script() -> Script {
    Script {
        name: "partition_pruning",
        steps: vec![
            Step::unordered(
                "CREATE TABLE diff_events (id INTEGER PRIMARY KEY, at TIMESTAMP NOT NULL, payload VARCHAR2(20)) PARTITION BY RANGE (at) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) (PARTITION p_anchor VALUES LESS THAN (TIMESTAMP '2024-01-01 00:00:00'))",
            ),
            Step::unordered(
                "INSERT INTO diff_events VALUES (1, TIMESTAMP '2024-03-05 10:00:00', 'a')",
            ),
            Step::unordered(
                "INSERT INTO diff_events VALUES (2, TIMESTAMP '2024-03-06 10:00:00', 'b')",
            ),
            Step::unordered(
                "INSERT INTO diff_events VALUES (3, TIMESTAMP '2024-04-01 10:00:00', 'c')",
            ),
            // Point-in-one-partition predicate: stock prunes the rest.
            Step::ordered(
                "SELECT id, payload FROM diff_events WHERE at = TIMESTAMP '2024-03-05 10:00:00' ORDER BY id",
            ),
            // Range covering two partitions.
            Step::ordered(
                "SELECT id FROM diff_events WHERE at >= TIMESTAMP '2024-03-05 00:00:00' AND at < TIMESTAMP '2024-03-07 00:00:00' ORDER BY id",
            ),
            // Unbounded scan visits everything under any control.
            Step::ordered("SELECT id FROM diff_events ORDER BY id"),
        ],
        export_tables: vec!["diff_events".into()],
    }
}

/// NUMBER-keyed fixture: K2 canonical keys make every representation of one
/// numeric value share key bytes, so the differential matrix (forced scans vs
/// every access path) must agree exactly across mixed integer/decimal input,
/// probes in either representation, joins and ranges.
fn number_key_script() -> Script {
    Script {
        name: "number_keys",
        steps: vec![
            Step::unordered(
                "CREATE TABLE diff_num (id NUMBER PRIMARY KEY, tag VARCHAR2(10), amount NUMBER(12,2))",
            ),
            Step::unordered("CREATE INDEX diff_num_amount ON diff_num (amount)"),
            // Mixed representations: integer input keeps the Int64 fast path,
            // decimal input stores Decimal â€” same NUMBER values either way.
            Step::unordered("INSERT INTO diff_num VALUES (1, 'one', 10.5)"),
            Step::unordered("INSERT INTO diff_num VALUES (2.0, 'two', 20)"),
            Step::unordered("INSERT INTO diff_num VALUES (3, 'three', 30.25)"),
            Step::unordered("INSERT INTO diff_num VALUES (5.00, 'five', 10.5)"),
            // Equality probes in both representations must find the same rows.
            Step::ordered("SELECT id, tag FROM diff_num WHERE id = 1"),
            Step::ordered("SELECT id, tag FROM diff_num WHERE id = 1.0"),
            Step::ordered("SELECT id, tag FROM diff_num WHERE id = 2"),
            Step::ordered("SELECT id, tag FROM diff_num WHERE id = 2.00"),
            // Secondary-index probe on mixed-representation amounts.
            Step::ordered("SELECT id FROM diff_num WHERE amount = 10.5 ORDER BY id"),
            Step::ordered("SELECT id FROM diff_num WHERE amount = 10.50 ORDER BY id"),
            // Range crossing several representations.
            Step::ordered("SELECT id FROM diff_num WHERE id >= 1.5 AND id < 5 ORDER BY id"),
            Step::ordered("SELECT id FROM diff_num WHERE id BETWEEN 2 AND 5.0 ORDER BY id"),
        ],
        export_tables: vec!["diff_num".into()],
    }
}

/// NUMBER-keyed join: probes canonicalize exactly like stored keys, so joins
/// across representations match every row regardless of which access path
/// the plan controls select.
fn number_join_script() -> Script {
    Script {
        name: "number_join",
        steps: vec![
            Step::unordered("CREATE TABLE diff_na (id NUMBER PRIMARY KEY, v INTEGER)"),
            Step::unordered("CREATE TABLE diff_nb (id NUMBER PRIMARY KEY, w INTEGER)"),
            Step::unordered("INSERT INTO diff_na VALUES (1, 10)"),
            Step::unordered("INSERT INTO diff_na VALUES (2.0, 20)"),
            Step::unordered("INSERT INTO diff_na VALUES (3, 30)"),
            Step::unordered("INSERT INTO diff_nb VALUES (1.0, 100)"),
            Step::unordered("INSERT INTO diff_nb VALUES (2, 200)"),
            Step::unordered("INSERT INTO diff_nb VALUES (4.00, 400)"),
            Step::ordered(
                "SELECT a.id, a.v, b.w FROM diff_na a JOIN diff_nb b ON a.id = b.id ORDER BY a.id",
            ),
            Step::ordered("SELECT COUNT(*) FROM diff_na a JOIN diff_nb b ON a.id = b.id"),
        ],
        export_tables: vec!["diff_na".into(), "diff_nb".into()],
    }
}

#[tokio::test]
async fn differential_simple_select_memory() {
    differential_fixture(Backend::Memory, &simple_select_script()).await;
}

#[tokio::test]
async fn differential_simple_select_file() {
    differential_fixture(Backend::File, &simple_select_script()).await;
}

#[tokio::test]
async fn differential_join_memory() {
    differential_fixture(Backend::Memory, &join_script()).await;
}

#[tokio::test]
async fn differential_join_file() {
    differential_fixture(Backend::File, &join_script()).await;
}

#[tokio::test]
async fn differential_number_keys_memory() {
    differential_fixture(Backend::Memory, &number_key_script()).await;
}

#[tokio::test]
async fn differential_number_keys_file() {
    differential_fixture(Backend::File, &number_key_script()).await;
}

#[tokio::test]
async fn differential_number_join_memory() {
    differential_fixture(Backend::Memory, &number_join_script()).await;
}

#[tokio::test]
async fn differential_number_join_file() {
    differential_fixture(Backend::File, &number_join_script()).await;
}

#[tokio::test]
async fn differential_errors_memory() {
    differential_fixture(Backend::Memory, &error_semantics_script()).await;
}

#[tokio::test]
async fn differential_errors_file() {
    differential_fixture(Backend::File, &error_semantics_script()).await;
}

#[tokio::test]
async fn differential_partition_pruning_memory() {
    differential_fixture(Backend::Memory, &pruning_script()).await;
}

#[tokio::test]
async fn differential_partition_pruning_file() {
    differential_fixture(Backend::File, &pruning_script()).await;
}

// ---------------------------------------------------------------------------
// Handwritten expected results independent of the engine
// ---------------------------------------------------------------------------

#[tokio::test]
async fn handwritten_expected_simple_select() {
    let mut fixture = Fixture::new(Backend::Memory).await;
    let (trace, _) = run_script(&mut fixture, &simple_select_script(), ALL_OFF).await;
    // Step 4: point lookup id=1 returns exactly alice's row.
    let Outcome::Rows { rows, .. } = &trace[4] else {
        panic!("step 4 must be rows: {:?}", trace[4])
    };
    assert_eq!(rows.len(), 1);
    assert!(rows[0].contains("I1;"), "id value in {}", rows[0]);
    assert!(rows[0].contains("S5:alice;"), "name value in {}", rows[0]);
    // Step 10: NULL name never matches <>'alice'.
    let Outcome::Rows { rows, .. } = &trace[10] else {
        panic!("step 10 must be rows")
    };
    let ids: Vec<&str> = rows.iter().map(|r| r.as_str()).collect();
    assert!(
        !ids.iter().any(|row| row.contains("I3;")),
        "NULL-name row must not satisfy <>'alice': {ids:?}"
    );
    // Final export has exactly three rows including the NULL-name row.
    let Outcome::Rows { rows, .. } = trace.last().unwrap() else {
        panic!("export must be rows")
    };
    assert_eq!(rows.len(), 3, "export multiset: {rows:?}");
}

#[tokio::test]
async fn handwritten_expected_join_counts() {
    let mut fixture = Fixture::new(Backend::Memory).await;
    let (trace, _) = run_script(&mut fixture, &join_script(), ALL_OFF).await;
    // Step 11: COUNT over the join is 3 (two rows for account 1, one for 2;
    // account 3 and the NULL-key row never match).
    let Outcome::Rows { rows, .. } = &trace[11] else {
        panic!("step 11 must be rows: {:?}", trace[11])
    };
    assert_eq!(rows.len(), 1);
    assert!(rows[0].contains("I3;"), "join count in {}", rows[0]);
}

// ---------------------------------------------------------------------------
// Generated tiny cases: all 64 switch combinations
// ---------------------------------------------------------------------------

/// xorshift64* â€” fixed-seed deterministic generator. No wall clock, no
/// system entropy: every run of this suite sees identical objects.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Generate a deterministic small script: one table, seeded rows with
/// controlled NULL placement, then point/range/equality/aggregate queries.
/// All shapes are exercised: point scans (PK equality), full scans
/// (non-indexed column predicates), simple-plan fast path, projected and
/// full-width reads.
fn generated_script(seed: u64) -> Script {
    let mut rng = Rng(seed);
    let mut steps = vec![Step::unordered(
        "CREATE TABLE gen_t (id INTEGER PRIMARY KEY, v INTEGER, s VARCHAR2(12))",
    )];
    let rows = 8 + rng.below(8); // 8..15 rows
    for id in 1..=rows {
        let v = rng.below(5) as i64; // heavy duplication: grouping/duplicates
        let s = if rng.below(4) == 0 {
            "NULL".to_string()
        } else {
            format!("'s{}'", rng.below(3))
        };
        steps.push(Step::unordered(format!(
            "INSERT INTO gen_t VALUES ({id}, {v}, {s})"
        )));
    }
    // Point lookups through the simple-plan fast path; repeated text for the
    // caches.
    for _ in 0..4 {
        let id = 1 + rng.below(rows);
        steps.push(Step::ordered(format!(
            "SELECT id, v FROM gen_t WHERE id = {id}"
        )));
    }
    steps.push(Step::ordered("SELECT id, v FROM gen_t WHERE id = 1"));
    steps.push(Step::ordered("SELECT id, v FROM gen_t WHERE id = 1"));
    // Range scans with deterministic ordering.
    for _ in 0..3 {
        let lo = 1 + rng.below(rows);
        let hi = lo + rng.below(rows + 1 - lo);
        steps.push(Step::ordered(format!(
            "SELECT id, s FROM gen_t WHERE id >= {lo} AND id <= {hi} ORDER BY id"
        )));
    }
    // Full scans over non-indexed columns, unordered multiset comparison.
    for _ in 0..3 {
        let v = rng.below(5);
        steps.push(Step::unordered(format!(
            "SELECT id, v, s FROM gen_t WHERE v = {v}"
        )));
    }
    // Aggregates with and without grouping. Duplicated v values make the
    // grouping interesting.
    steps.push(Step::ordered("SELECT COUNT(*) FROM gen_t"));
    steps.push(Step::ordered(
        "SELECT v, COUNT(*) FROM gen_t GROUP BY v ORDER BY v",
    ));
    steps.push(Step::ordered(
        "SELECT s, COUNT(*) FROM gen_t GROUP BY s ORDER BY s",
    ));
    // LIMIT with a unique final sort key (PK) so ties cannot reorder.
    steps.push(Step::ordered(
        "SELECT id, v FROM gen_t ORDER BY v, id FETCH FIRST 4 ROWS ONLY",
    ));
    // Updates and deletes ride the same scan machinery.
    steps.push(Step::unordered("UPDATE gen_t SET v = v + 100 WHERE v = 0"));
    steps.push(Step::unordered("DELETE FROM gen_t WHERE v = 1"));
    steps.push(Step::ordered("SELECT COUNT(*) FROM gen_t"));
    Script {
        name: "generated",
        steps,
        export_tables: vec!["gen_t".into()],
    }
}

#[tokio::test]
async fn differential_generated_all_64_combinations_memory() {
    for seed in [0xC0FFEE, 0x5EED] {
        let script = generated_script(seed);
        let mut fixture = Fixture::new(Backend::Memory).await;
        let (reference, _) = run_script(&mut fixture, &script, ALL_OFF).await;
        // Every step must succeed or fail identically; sanity: the reference
        // run itself must not contain internal errors.
        for outcome in &reference {
            if let Outcome::Error(category) = outcome {
                assert_ne!(
                    *category, "internal",
                    "seed {seed:#x} hit an internal error in stock execution"
                );
            }
        }
        for bits in 0..64 {
            let controls = combination(bits);
            let mut fixture = Fixture::new(Backend::Memory).await;
            let (trace, _) = run_script(&mut fixture, &script, controls).await;
            assert_eq!(
                trace, reference,
                "generated seed {seed:#x} diverged under combination {bits:06b}"
            );
        }
    }
}

#[tokio::test]
async fn differential_generated_all_64_combinations_file() {
    let script = generated_script(0xC0FFEE);
    let mut fixture = Fixture::new(Backend::File).await;
    let (reference, _) = run_script(&mut fixture, &script, ALL_OFF).await;
    for bits in 0..64 {
        let controls = combination(bits);
        let mut fixture = Fixture::new(Backend::File).await;
        let (trace, _) = run_script(&mut fixture, &script, controls).await;
        assert_eq!(
            trace, reference,
            "generated file seed diverged under combination {bits:06b}"
        );
    }
}

// ---------------------------------------------------------------------------
// Transaction shape: commit and rollback consistency across controls
// ---------------------------------------------------------------------------

/// Interleave writes across the two fixture sessions with commit/rollback,
/// then compare final table state under each single switch. Sessions use
/// explicit transactions (not autocommit) so rollback discards are part of
/// the compared state.
#[tokio::test]
async fn differential_transaction_shapes() {
    async fn trace(backend: Backend, controls: PlanControls) -> Vec<Outcome> {
        let mut fixture = Fixture::new(backend).await;
        fixture.alice.set_plan_controls(controls);
        fixture.bob.set_plan_controls(controls);
        let mut out = Vec::new();
        for step in [
            "CREATE TABLE txn_t (id INTEGER PRIMARY KEY, v INTEGER)",
            "INSERT INTO txn_t VALUES (1, 1)",
        ] {
            out.push(run_statement(&mut fixture.alice, step, false).await);
        }
        fixture.alice.commit().await.unwrap();
        // Uncommitted insert invisible to the other session; committed row
        // visible.
        out.push(run_statement(&mut fixture.bob, "INSERT INTO txn_t VALUES (2, 2)", false).await);
        out.push(
            run_statement(
                &mut fixture.alice,
                "SELECT id, v FROM txn_t ORDER BY id",
                true,
            )
            .await,
        );
        // Rollback discards the second row.
        fixture.bob.rollback().await.unwrap();
        out.push(
            run_statement(
                &mut fixture.alice,
                "SELECT id, v FROM txn_t ORDER BY id",
                true,
            )
            .await,
        );
        // Update + commit through the writer session.
        out.push(
            run_statement(
                &mut fixture.bob,
                "UPDATE txn_t SET v = 10 WHERE id = 1",
                false,
            )
            .await,
        );
        fixture.bob.commit().await.unwrap();
        out.push(
            run_statement(
                &mut fixture.alice,
                "SELECT id, v FROM txn_t ORDER BY id",
                true,
            )
            .await,
        );
        out
    }

    let reference = trace(Backend::Memory, ALL_OFF).await;
    for switch in 0..6 {
        let controlled = trace(Backend::Memory, single_switch(switch)).await;
        assert_eq!(
            controlled,
            reference,
            "transaction shape diverged under switch {}",
            switch_name(switch)
        );
    }
    let all = trace(Backend::Memory, ALL_ON).await;
    assert_eq!(
        all, reference,
        "transaction shape diverged under all switches"
    );
}

// ---------------------------------------------------------------------------
// Counter self-test: evidence plumbing counts what it claims
// ---------------------------------------------------------------------------

#[tokio::test]
async fn counters_distinguish_execution_paths() {
    let mut fixture = Fixture::new(Backend::Memory).await;
    let script = simple_select_script();
    let (_, stock) = run_script(&mut fixture, &script, ALL_OFF).await;
    // Stock uses the simple fast path for the point lookups and decodes
    // projections for the narrow SELECTs.
    assert!(stock.simple_selects > 0, "stock stats: {stock:?}");
    assert!(stock.projected_row_decodes > 0, "stock stats: {stock:?}");
    assert!(stock.point_scans > 0, "stock stats: {stock:?}");
    assert!(
        stock.parse_cache_hits > 0,
        "repeated SQL must hit the parse cache"
    );

    let mut fixture = Fixture::new(Backend::Memory).await;
    let (_, scan) = run_script(&mut fixture, &join_script(), ALL_OFF).await;
    assert!(
        scan.join_lookup_scans > 0,
        "selective inner join must use lookup scans in stock mode: {scan:?}"
    );

    let mut fixture = Fixture::new(Backend::Memory).await;
    let (_, pruning) = run_script(&mut fixture, &pruning_script(), ALL_OFF).await;
    assert!(
        pruning.partitions_pruned > 0,
        "bounded partition scan must prune in stock mode: {pruning:?}"
    );
}

// ---------------------------------------------------------------------------
// Reopen consistency: file state survives close/reopen under either control
// ---------------------------------------------------------------------------

#[tokio::test]
async fn file_reopen_preserves_committed_state() {
    let mut fixture = Fixture::new(Backend::File).await;
    assert_eq!(fixture.backend, Backend::File);
    fixture
        .alice
        .execute(
            "CREATE TABLE reopen_t (id INTEGER PRIMARY KEY, v VARCHAR2(10))",
            &[],
        )
        .await
        .unwrap();
    fixture
        .alice
        .execute("INSERT INTO reopen_t VALUES (1, 'one')", &[])
        .await
        .unwrap();
    fixture.alice.commit().await.unwrap();
    fixture.reopen().await;
    let result = fixture
        .alice
        .execute("SELECT id, v FROM reopen_t ORDER BY id", &[])
        .await
        .unwrap();
    let rows = rows(result).await;
    assert_eq!(
        rows,
        vec![vec![
            trixdb_core::Value::Int64(1),
            trixdb_core::Value::Varchar("one".into())
        ]]
    );
}

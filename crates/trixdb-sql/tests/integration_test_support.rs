// Consolidated test-support integration test binary for trixdb-sql.
#![cfg(feature = "test-support")]
#![allow(dead_code)]

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
mod support;

#[path = "suites/consistency_gate.rs"]
mod consistency_gate;
#[path = "suites/covering_engagement.rs"]
mod covering_engagement;
#[path = "suites/differential.rs"]
mod differential;
#[path = "suites/e5_workspace.rs"]
mod e5_workspace;
#[path = "suites/enforcement_elimination.rs"]
mod enforcement_elimination;
#[path = "suites/join_count_sweep.rs"]
mod join_count_sweep;
#[path = "suites/k3_matrix.rs"]
mod k3_matrix;
#[path = "suites/merge_join.rs"]
mod merge_join;
#[path = "suites/parameter_order.rs"]
mod parameter_order;
#[path = "suites/plan_equivalence.rs"]
mod plan_equivalence;
#[path = "suites/program_reuse.rs"]
mod program_reuse;
#[path = "suites/scan_budget.rs"]
mod scan_budget;
#[path = "suites/trigger_cache.rs"]
mod trigger_cache;

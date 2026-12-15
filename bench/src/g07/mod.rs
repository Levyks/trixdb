//! G07 measurement toolkit: scoped allocator, rig, layer workers, workload
//! grid, versioned report and the paired comparison tool.
//!
//! Binaries: `layer_baseline` (runs layers and grid points, writes a report)
//! and `g07_compare` (paired runs, comparison, report validation).

pub mod alloc;
pub mod hist;
pub mod report;
pub mod manifest;
pub mod data;
pub mod rig;
pub mod fixture;
pub mod layers;
pub mod runner;
pub mod points;
pub mod grid;
pub mod compare;
#[cfg(test)]
mod cli_tests;

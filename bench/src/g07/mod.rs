//! G07 measurement toolkit: scoped allocator, rig, layer workers, workload
//! grid, versioned report and the paired comparison tool.
//!
//! Binaries: `layer_baseline` (runs layers and grid points, writes a report)
//! and `g07_compare` (paired runs, comparison, report validation).

pub mod alloc;
#[cfg(test)]
mod cli_tests;
pub mod compare;
pub mod data;
pub mod fixture;
pub mod grid;
pub mod hist;
pub mod layers;
pub mod manifest;
pub mod points;
pub mod report;
pub mod rig;
pub mod runner;

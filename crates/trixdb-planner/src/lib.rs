//! Algebraic rewrites, property inference and access selection over the
//! bound logical tree.
//!
//! Enforced acyclic boundary: depends ONLY on `trixdb-core`, `trixdb-ir`, and
//! `trixdb-catalog`. Zero `trixdb-syntax`, zero `trixdb-storage`, zero `trixdb-executor`.

pub mod access;
pub mod logical;
pub mod nulls;
pub mod properties;
mod range;
pub mod simplify;

pub use range::{IndexRangeChoice, RangeConjunct, RangeOrder, choose_index_range};

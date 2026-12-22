//! Ordered key encoding, projected row decoding, partition bounds, and
//! transactional row/index mutation primitives for TrixDB (T10, G17).
//!
//! Enforced acyclic boundary: depends ONLY on `trixdb-core`, `trixdb-storage`,
//! `trixdb-catalog`, `trixdb-ir`, and `chrono`. Zero `trixdb-syntax`, zero `executor`,
//! zero `session` hooks.

#[cfg(feature = "test-support")]
pub mod consistency;
pub mod encode;
pub mod keyutil;
pub mod mutate;
pub mod partition_runtime;
pub mod values;

pub use encode::*;
pub use keyutil::*;
pub use mutate::*;
pub use partition_runtime::*;

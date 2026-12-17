//! The diagnostics area: what the last statement reported beside its result.
//!
//! Conditions are kept as neutral errors; the frontend that shows them chooses
//! numbers and wording.

pub use trixdb_ir::mysql::{Condition, Level as ConditionLevel};

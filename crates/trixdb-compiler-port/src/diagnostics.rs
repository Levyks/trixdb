//! The diagnostics area: what the last statement reported beside its result.
//!
//! Conditions are kept as neutral errors; the frontend that shows them chooses
//! numbers and wording.

use trixdb_core::DbError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionLevel {
    Note,
    Warning,
    Error,
}

impl ConditionLevel {
    pub fn name(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Warning => "Warning",
            Self::Error => "Error",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Condition {
    pub level: ConditionLevel,
    pub error: DbError,
}

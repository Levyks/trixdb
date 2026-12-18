//! Declared constraint enforcement and validation state.

use serde::{Deserialize, Serialize};

/// Whether a declared constraint is enforced on writes, whether existing rows
/// are known to satisfy it and when a transaction checks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConstraintState {
    pub enabled: bool,
    /// A disabled but validated constraint forbids every write to its table.
    pub validated: bool,
    /// A transaction may put the check off until it commits.
    pub deferrable: bool,
    /// Transactions start with the check put off.
    pub deferred: bool,
    /// The author vouches for rows that were not validated. Only shown.
    pub rely: bool,
}

impl ConstraintState {
    pub const ENABLED_VALIDATED: Self = Self {
        enabled: true,
        validated: true,
        deferrable: false,
        deferred: false,
        rely: false,
    };
    pub const ENABLED_NOT_VALIDATED: Self = Self {
        validated: false,
        ..Self::ENABLED_VALIDATED
    };
    pub const DISABLED: Self = Self {
        enabled: false,
        ..Self::ENABLED_NOT_VALIDATED
    };

    /// Every row, at every moment, satisfies the constraint.
    pub fn always_holds(self) -> bool {
        self.enabled && self.validated && !self.deferrable
    }

    /// New rows are checked when they are written, not later. A deferrable
    /// constraint whose transaction state is immediate still checks then; the
    /// engine accepts no deferred state it cannot enforce.
    pub fn checked_per_row(self) -> bool {
        self.enabled && !self.deferred
    }
}

impl Default for ConstraintState {
    fn default() -> Self {
        Self::ENABLED_VALIDATED
    }
}

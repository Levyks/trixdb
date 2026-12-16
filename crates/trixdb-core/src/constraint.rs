//! Declared constraint enforcement and validation state.

use serde::{Deserialize, Serialize};

/// Whether a declared constraint is enforced on writes and whether existing
/// rows are known to satisfy it. A disabled constraint is never validated:
/// disabling clears validation until an explicit `ENABLE VALIDATE` succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConstraintState {
    pub enabled: bool,
    pub validated: bool,
}

impl ConstraintState {
    pub const ENABLED_VALIDATED: Self = Self {
        enabled: true,
        validated: true,
    };
    pub const ENABLED_NOT_VALIDATED: Self = Self {
        enabled: true,
        validated: false,
    };
    pub const DISABLED: Self = Self {
        enabled: false,
        validated: false,
    };

    /// Canonicalize: a disabled constraint carries no validation claim.
    pub fn normalized(mut self) -> Self {
        if !self.enabled {
            self.validated = false;
        }
        self
    }
}

impl Default for ConstraintState {
    fn default() -> Self {
        Self::ENABLED_VALIDATED
    }
}

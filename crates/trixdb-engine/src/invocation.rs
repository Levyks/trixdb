//! Stored definition invocation frames and effective rights policy (G13, D7).

use trixdb_catalog::{CreationContext, Definition, RightsPolicy};
use trixdb_core::DbError;

pub const MAX_NESTED_INVOCATION_DEPTH: u32 = 32;
/// Bound on nested diagnostic cause entries rendered for the outer caller.
pub const MAX_CAUSE_CHAIN: usize = 8;

/// One nested execution frame for a persisted stored object (view, default,
/// generated column, check, trigger, procedure, function, package).
///
/// Retains the parent snapshot, write overlay, locks, budgets, and cancellation
/// while switching ONLY the definition's language context, unqualified name
/// scope, and verified effective rights (G13.C).
#[derive(Debug, Clone)]
pub struct Invocation<'a> {
    pub definition: &'a Definition,
    pub caller_user: &'a str,
    pub caller_read_only: bool,
    pub depth: u32,
    cause_chain: Vec<String>,
}

impl<'a> Invocation<'a> {
    /// Enter a nested invocation frame, enforcing recursion depth and
    /// read-only restriction inheritance (G03.D, G13.B/C).
    pub fn enter(
        definition: &'a Definition,
        caller_user: &'a str,
        caller_read_only: bool,
        parent_depth: u32,
    ) -> Result<Self, DbError> {
        let depth = parent_depth + 1;
        if depth > MAX_NESTED_INVOCATION_DEPTH {
            return Err(trixdb_dialect_oracle::raise::recursive_sql_depth(
                MAX_NESTED_INVOCATION_DEPTH as usize,
            ));
        }
        Ok(Self {
            definition,
            caller_user,
            caller_read_only,
            depth,
            cause_chain: Vec::new(),
        })
    }

    /// Enter after validating recorded dependency versions on the current
    /// catalog cut, so a dropped/recreated dependency never runs stale code
    /// (G13.B).
    pub fn enter_checked(
        definition: &'a Definition,
        caller_user: &'a str,
        caller_read_only: bool,
        parent_depth: u32,
        catalog: &trixdb_catalog::CatalogState,
    ) -> Result<Self, DbError> {
        definition.validate_dependencies(catalog)?;
        Self::enter(definition, caller_user, caller_read_only, parent_depth)
    }

    /// Record one bounded cause entry for diagnostics rendered for the outer
    /// caller (G13.C). Existing entries are preserved up to [`MAX_CAUSE_CHAIN`].
    pub fn record_cause(&mut self, cause: impl Into<String>) {
        if self.cause_chain.len() < MAX_CAUSE_CHAIN {
            self.cause_chain.push(cause.into());
        }
    }

    /// The bounded nested cause chain (outer -> inner).
    pub fn cause_chain(&self) -> &[String] {
        &self.cause_chain
    }

    /// Effective schema / language context used to parse and bind unqualified
    /// references inside this stored definition.
    pub fn language_context(&self) -> &CreationContext {
        &self.definition.creation
    }

    /// Effective authorization principal according to the persisted [`RightsPolicy`].
    pub fn effective_principal<'b>(&'b self, owner_name: &'b str) -> &'b str {
        match self.definition.rights {
            RightsPolicy::Definer => owner_name,
            RightsPolicy::CurrentUser => self.caller_user,
        }
    }

    /// Nested frames can NEVER switch off the caller's read-only restriction.
    pub fn effective_read_only(&self) -> bool {
        self.caller_read_only
    }
}

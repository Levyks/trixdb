//! Creation contexts and persisted executable definition metadata (T3, T5, G13).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use trixdb_core::Dialect;

/// The language context under which a stored object was created.
/// Persisted with tables, views, defaults, checks, and program units so stored
/// expressions always re-parse and re-bind under their definition context.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CreationContext {
    pub dialect: Dialect,
    pub schema: String,
    pub empty_string_as_null: bool,
}

impl Default for CreationContext {
    fn default() -> Self {
        Self {
            dialect: Dialect::Oracle,
            schema: "DEFAULT".to_string(),
            empty_string_as_null: true,
        }
    }
}

/// Execution rights policy for stored definitions (G13, Decision D7).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RightsPolicy {
    /// Execute with the owning schema/principal's privileges (Oracle default / triggers).
    #[default]
    Definer,
    /// Execute with the invoking caller's privileges (`AUTHID CURRENT_USER`).
    CurrentUser,
}

/// Kind of persisted executable definition (G13.A).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DefinitionKind {
    View,
    ColumnDefault,
    GeneratedColumn,
    CheckConstraint,
    ExpressionIndex,
    Procedure,
    Function,
    Package,
    Trigger,
}

/// Dependency edge tracked on a stored definition (G13.B).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Dependency {
    pub target_schema: String,
    pub target_name: String,
    pub target_id: Option<u32>,
    pub target_version: u64,
}

/// Persisted executable definition metadata carrying immutable creation context,
/// rights policy, owner identity, and recorded dependencies (G13.A/B).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Definition {
    pub id: u64,
    pub kind: DefinitionKind,
    pub source: Arc<str>,
    pub creation: CreationContext,
    pub rights: RightsPolicy,
    pub owner_id: u64,
    pub references: Arc<[Dependency]>,
}

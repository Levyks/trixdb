//! Compile-time dialect semantics value types shared across frontends and planner (G14, T13).

use trixdb_core::Dialect;

use crate::NullPlacement;

/// String concatenation NULL behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConcatMode {
    EmptyIfOneNull,
    PropagateNull,
}

/// UNIQUE constraint NULL participation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UniqueNulls {
    ExemptAllNull,
    ExemptAnyNull,
}

/// Zero-based bind-parameter slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ParamSlot(pub u32);

/// Semantic version of the dialect implementation.
pub const SEMANTICS_VERSION: u32 = 1;

/// Complete compile-time dialect semantics consumed as plain values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DialectSemantics {
    pub dialect: Dialect,
    pub null_ordering_ascending: NullPlacement,
    pub null_ordering_descending: NullPlacement,
    pub concat: ConcatMode,
    pub unique_nulls: UniqueNulls,
    pub empty_string_as_null: bool,
}

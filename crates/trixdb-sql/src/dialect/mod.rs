//! Dialect semantics as compile-time value types.
//!
//! Execution consumes these lowered values; nothing dispatches dynamically
//! per cell. The match over the two supported dialects is closed and lives
//! here — adding a dialect or a semantic dimension fails compilation in this
//! module rather than scattering behavior across the executor.
//!
//! Scope note: this module currently hosts the semantic *descriptions* and
//! the compilation fingerprint. Full behavioral adoption of every dimension
//! (NULL ordering placement, concatenation modes, unique-NULL policy) is
//! roadmap item D3; until then the values document the target semantics and
//! the fingerprint already captures every dimension that affects
//! compilation, so cached plans can never be silently reused across a
//! semantic boundary.

pub mod mysql;
pub mod oracle;

use trixdb_core::Dialect;

/// Where NULLs sort relative to non-NULL values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NullPlacement {
    First,
    Last,
}

/// String concatenation NULL behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConcatMode {
    /// Oracle `||`/`CONCAT` treats one NULL operand as the empty string; two
    /// NULL operands produce NULL.
    EmptyIfOneNull,
    /// MySQL `CONCAT` produces NULL when any operand is NULL.
    PropagateNull,
}

/// UNIQUE constraint NULL participation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UniqueNulls {
    /// Oracle-style: rows whose key is entirely NULL are exempt from the
    /// unique constraint; partial-NULL composite keys still conflict.
    ExemptAllNull,
    /// MySQL-style: any key containing NULL is exempt.
    ExemptAnyNull,
}

/// One resolved ORDER BY key after binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BoundSort {
    /// Zero-based position in the input row.
    pub slot: usize,
    pub descending: bool,
    pub nulls: NullPlacement,
}

/// Zero-based bind-parameter slot. Slot assignment is lexical and fixed
/// before planning; see roadmap item D2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ParamSlot(pub u32);

/// Semantic version of the dialect implementation. Bumped whenever any
/// semantic decision changes, so persisted or cached compilation artifacts
/// can never silently cross a behavior boundary.
pub const SEMANTICS_VERSION: u32 = 1;

/// The complete set of dialect semantics relevant to compilation. Produced
/// once per session configuration and consumed as plain values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DialectSemantics {
    pub dialect: Dialect,
    pub null_ordering_ascending: NullPlacement,
    pub null_ordering_descending: NullPlacement,
    pub concat: ConcatMode,
    pub unique_nulls: UniqueNulls,
    /// Oracle-compatible normalization of `''` to SQL NULL. Remains an
    /// explicit user override in `SessionConfig`; the dialect default only
    /// seeds it.
    pub empty_string_as_null: bool,
}

impl DialectSemantics {
    /// Closed dispatch over the supported dialects.
    pub fn for_dialect(dialect: Dialect) -> Self {
        match dialect {
            Dialect::Oracle => oracle::SEMANTICS,
            Dialect::MySql => mysql::SEMANTICS,
        }
    }
}

/// Compilation-relevant fingerprint of a session configuration. Two sessions
/// with equal fingerprints compile identically; any difference — including
/// future collation, time zone or mode options — must be added here and in
/// the comparison before artifacts may be shared.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DialectFingerprint {
    pub dialect: Dialect,
    /// Normalized (canonical) default schema.
    pub schema: String,
    pub empty_string_as_null: bool,
    pub semantics_version: u32,
}

impl crate::SessionConfig {
    /// Fingerprint capturing every compilation-relevant configuration input.
    /// Mutable autocommit is transaction state, not compilation input, and is
    /// deliberately excluded.
    pub fn fingerprint(&self) -> DialectFingerprint {
        DialectFingerprint {
            dialect: self.dialect,
            schema: crate::ident::fold_unquoted(&self.schema, self.dialect),
            empty_string_as_null: self.empty_string_as_null,
            semantics_version: SEMANTICS_VERSION,
        }
    }
}

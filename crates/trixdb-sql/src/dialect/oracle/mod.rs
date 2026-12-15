//! Oracle dialect semantics.

use super::{ConcatMode, DialectSemantics, UniqueNulls};
use trixdb_ir::NullPlacement;
use trixdb_core::Dialect;

/// Oracle: NULLs sort last ascending and first descending by default;
/// concatenation treats a single NULL operand as empty; unique constraints
/// exempt only all-NULL keys; empty strings normalize to NULL.
pub const SEMANTICS: DialectSemantics = DialectSemantics {
    dialect: Dialect::Oracle,
    null_ordering_ascending: NullPlacement::Last,
    null_ordering_descending: NullPlacement::First,
    concat: ConcatMode::EmptyIfOneNull,
    unique_nulls: UniqueNulls::ExemptAllNull,
    empty_string_as_null: true,
};

mod diagnostic;
pub mod raise;

pub use diagnostic::{OracleProfile, code, diagnose, render, sqlerrm};

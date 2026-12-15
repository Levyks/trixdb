//! MySQL dialect semantics.

use super::{ConcatMode, DialectSemantics, UniqueNulls};
use trixdb_ir::NullPlacement;
use trixdb_core::Dialect;

/// MySQL: NULLs sort first ascending and last descending by default; CONCAT
/// propagates NULL; unique constraints exempt any key containing NULL;
/// empty strings stay empty strings.
pub const SEMANTICS: DialectSemantics = DialectSemantics {
    dialect: Dialect::MySql,
    null_ordering_ascending: NullPlacement::First,
    null_ordering_descending: NullPlacement::Last,
    concat: ConcatMode::PropagateNull,
    unique_nulls: UniqueNulls::ExemptAnyNull,
    empty_string_as_null: false,
};

mod diagnostic;
pub mod raise;

pub use diagnostic::{EMITTED_CODES, MysqlProfile, code, diagnose, render, sqlstate};

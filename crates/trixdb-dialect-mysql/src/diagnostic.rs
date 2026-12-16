//! MySQL renderer entry points; the pure classification table lives in the
//! parser-free compiler port while this crate owns the profile type used by
//! the SQL frontend.

use trixdb_core::{DbError, Diagnostic, Fault, FaultContext};

/// Mode inputs of the MySQL renderer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct MysqlProfile;

pub use trixdb_compiler_port::mysql_diagnostics::{EMITTED_CODES, code, sqlstate};

/// Render a fault for a MySQL client.
pub fn render(fault: &Fault, _profile: &MysqlProfile) -> Diagnostic {
    trixdb_compiler_port::mysql_diagnostics::render(fault, &Default::default())
}

/// Render a condition surfaced in `context` for a MySQL client.
pub fn diagnose(error: &DbError, context: &FaultContext, _profile: &MysqlProfile) -> Diagnostic {
    trixdb_compiler_port::mysql_diagnostics::diagnose(error, context, &Default::default())
}

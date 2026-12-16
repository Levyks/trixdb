//! Oracle renderer entry points; the pure classification table lives in the
//! parser-free compiler port while this crate owns the profile type used by
//! the SQL frontend.

use trixdb_core::{DbError, Diagnostic, Fault, FaultContext};

/// Version and mode inputs of the Oracle renderer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct OracleProfile;

pub use trixdb_compiler_port::oracle_diagnostics::{code, sqlerrm};

/// Render a fault for an Oracle client.
pub fn render(fault: &Fault, _profile: &OracleProfile) -> Diagnostic {
    trixdb_compiler_port::oracle_diagnostics::render(fault, &Default::default())
}

/// Render a condition surfaced in `context` for an Oracle client.
pub fn diagnose(error: &DbError, context: &FaultContext, _profile: &OracleProfile) -> Diagnostic {
    trixdb_compiler_port::oracle_diagnostics::diagnose(error, context, &Default::default())
}

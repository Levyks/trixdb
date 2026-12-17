//! MySQL system variables (`@@name`, `@@session.name`, `@@global.name`).
//!
//! The parser-free defaults live in `trixdb-compiler-port`; this module keeps
//! the dialect-facing names and diagnostic mapping.

use trixdb_compiler_port::policy::MysqlSessionValues;
use trixdb_core::{DbError, Value};

/// The session values system variables read.
pub type SessionValues<'a> = MysqlSessionValues<'a>;

/// The server version the engine reports.
pub const SERVER_VERSION: &str = trixdb_compiler_port::policy::MYSQL_SERVER_VERSION;

/// The value of the system variable `name` (upper-case, without `@@`).
pub fn system_variable(session: &SessionValues<'_>, name: &str) -> Result<Value, DbError> {
    trixdb_compiler_port::policy::mysql_system_variable(session, name)
}

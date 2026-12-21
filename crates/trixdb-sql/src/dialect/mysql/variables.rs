//! MySQL system variables (`@@name`, `@@session.name`, `@@global.name`). The
//! engine owns their values; this module keeps what the dialect prints.

/// The server version the engine reports.
pub const SERVER_VERSION: &str = trixdb_compiler_port::policy::MYSQL_SERVER_VERSION;

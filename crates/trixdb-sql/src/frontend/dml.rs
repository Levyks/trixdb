//! Parser-free DML plan vocabulary owned by `trixdb-compiler-port`.
//!
//! The SQL frontends implement its lowering traits; the engine mutation
//! pipeline consumes the resulting owned plans. Parser ASTs stay inside the
//! frontend's plan implementations behind the port.

pub use trixdb_compiler_port::dml::*;

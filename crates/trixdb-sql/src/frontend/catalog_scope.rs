//! Parser-independent binder-scope port; the contract now lives in
//! `trixdb-compiler-port`. This module remains only as a compatibility path
//! for dialect crates while callers migrate to the port crate.

pub use trixdb_compiler_port::CatalogScope;

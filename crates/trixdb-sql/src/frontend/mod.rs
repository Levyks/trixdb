//! What both SQL frontends need over the syntax tree (G14.B). It holds no vendor
//! rule: a frontend passes its own in.

pub mod bind;
pub mod catalog_scope;
pub mod classify;
pub mod ddl;
pub mod dml;
pub mod expr_bind;
pub mod expr_utils;
pub mod lower;
pub mod script;
pub use catalog_scope::CatalogScope;
pub use trixdb_compiler_port::Effects as PortEffects;

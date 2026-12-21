//! What both SQL frontends need over the `sqlparser` tree and token stream
//! (G14.B). It holds no vendor rule: a frontend passes its own grammar in.

pub mod bind;
pub mod catalog_scope;
pub mod classify;
pub mod ddl;
pub mod dml;
pub mod expr_bind;
pub mod expr_utils;
pub mod lower;
pub mod origin;
pub mod script;
pub mod shape;
pub mod stored_text;
pub mod walk;
pub use catalog_scope::CatalogScope;
pub use origin::DefinitionNotes;
pub use trixdb_compiler_port::Effects as PortEffects;

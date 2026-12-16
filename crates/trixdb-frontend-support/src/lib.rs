//! What both SQL frontends need over the `sqlparser` tree and token stream
//! (G14.B). It holds no vendor rule: a frontend passes its own grammar in.

pub mod bind;
pub mod catalog_scope;
pub mod classify;
pub mod ddl;
pub mod lower;
pub mod origin;
pub mod program_cache;
pub mod script;
pub mod stored_text;
pub use catalog_scope::CatalogScope;
pub use origin::DefinitionNotes;
pub use program_cache::{ProgramCache, SharedProgramCache};

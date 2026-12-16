//! What both SQL frontends need over the `sqlparser` tree and token stream
//! (G14.B). It holds no vendor rule: a frontend passes its own grammar in.

pub mod bind;
pub mod classify;
pub mod ddl;
pub mod lower;
pub mod origin;
pub mod script;

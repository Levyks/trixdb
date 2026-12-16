//! Parser-free stored-language result contracts shared by the engine, SQL
//! frontend and Oracle dialect: cursor out-binds and scalar values.

use trixdb_core::Value;

use crate::cursor::HostCursor;

/// A variable value during block execution. Cursor values hold the streaming
/// query cursor produced by OPEN FOR; `C` is the cursor as its holder knows it.
pub enum VarValue<C = Box<dyn HostCursor>> {
    Null,
    Scalar(Value),
    Cursor(C),
}

impl<C> std::fmt::Debug for VarValue<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VarValue::Null => write!(f, "Null"),
            VarValue::Scalar(v) => write!(f, "Scalar({v:?})"),
            VarValue::Cursor(_) => write!(f, "Cursor(..)"),
        }
    }
}

/// One out-bind produced by a block, keyed by its 1-based positional or
/// named bind label exactly as the client sent it.
#[derive(Debug)]
pub struct PlsqlOutBind<C = Box<dyn HostCursor>> {
    pub label: String,
    pub value: VarValue<C>,
}

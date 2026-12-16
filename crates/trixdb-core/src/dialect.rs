/// SQL dialect mode for a session.
///
/// Oracle is the fully supported mode. `MySql` is reserved for the future
/// network adapter and currently only selects parser/identifier defaults; it
/// does not imply MySQL wire-protocol support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Dialect {
    Oracle,
    MySql,
}

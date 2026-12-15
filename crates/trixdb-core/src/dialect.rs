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

impl Dialect {
    /// Default ORDER BY NULL placement when the statement does not say
    /// NULLS FIRST/LAST explicitly (D3.4). Oracle sorts NULLs as the largest
    /// value — last ascending, first descending — while MySQL treats them as
    /// smaller than every value — first ascending, last descending. This is
    /// a positional rule resolved once at plan time, never a comparison
    /// property, so it is not itself reversed by DESC.
    pub fn default_nulls_first(self, desc: bool) -> bool {
        match self {
            Dialect::Oracle => desc,
            Dialect::MySql => !desc,
        }
    }
}

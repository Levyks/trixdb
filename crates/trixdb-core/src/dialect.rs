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

/// Unique-constraint NULL policy, persisted per constraint at creation time
/// (K3.2). Writers always follow the definition's policy, never the current
/// session dialect.
///
/// Oracle: multiple all-NULL keys are allowed, but a repeated partially NULL
/// composite whose remaining values are equal is rejected — uniqueness is
/// exempt only when every component is NULL.
/// MySQL: any key containing a NULL is exempt from uniqueness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum UniqueNulls {
    ExemptAllNull,
    ExemptAnyNull,
}

impl UniqueNulls {
    /// Oracle semantics: uniqueness applies unless every component is NULL.
    pub fn oracle() -> Self {
        Self::ExemptAllNull
    }

    /// Whether a unique guard/validation is required for this key.
    pub fn guard_required(&self, key: &[crate::Value]) -> bool {
        match self {
            UniqueNulls::ExemptAllNull => !key.iter().all(crate::Value::is_null),
            UniqueNulls::ExemptAnyNull => !key.iter().any(crate::Value::is_null),
        }
    }
}

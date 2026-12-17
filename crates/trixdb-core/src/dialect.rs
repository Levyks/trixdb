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

/// The vendor release a session speaks the language of. A release decides what
/// parses and which rules bind; stored definitions keep the one they were
/// written under.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Release {
    /// The newest release TrixDB follows: Oracle Database 23 and MySQL 8.4.
    #[default]
    Current,
    /// Oracle Database 11g Release 2.
    Oracle11,
}

impl Release {
    /// The release an Oracle version such as `11.2.0.2.0`, `11` or `23` names,
    /// or `None` for one TrixDB has no profile of.
    pub fn oracle(version: &str) -> Option<Self> {
        match version.trim().split('.').next()? {
            "11" => Some(Self::Oracle11),
            "23" | "26" => Some(Self::Current),
            _ => None,
        }
    }
}

/// What a text is written in: a dialect as one release of it speaks it,
/// under the SQL modes that affect its lexical grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Language {
    pub dialect: Dialect,
    pub release: Release,
    pub modes: crate::SqlModes,
}

impl From<Dialect> for Language {
    fn from(dialect: Dialect) -> Self {
        Self {
            dialect,
            release: Release::default(),
            modes: crate::SqlModes::DEFAULT,
        }
    }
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

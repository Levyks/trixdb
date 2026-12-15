//! Binder column scope moved to `trixdb-ir` (T3, G08.B) so `trixdb-catalog`
//! has zero dependency on `expr` or `trixdb-sql`.

use trixdb_core::{ColumnMeta, DataType, DbError, Rule};

/// A column visible to the binder. Column ordering is row ordering.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopeColumn {
    pub name: String,
    pub qualifier: Option<String>,
    pub data_type: DataType,
    pub hidden: bool,
    /// Set on the common column a USING or NATURAL join exposes: a qualified
    /// reference to a key of such a join is an error. `true` for NATURAL.
    pub join_key: Option<bool>,
    /// The spelling the column was declared with, which MySQL shows as the
    /// heading of a `*` expansion. `name` stays the resolution key.
    pub spelling: Option<String>,
    /// MySQL `COLUMN_TYPE` (`year`, `tinyint`, `float`, …). Empty when the
    /// column has no declaration beyond [`DataType`].
    pub declared: String,
}

impl ScopeColumn {
    pub fn with_spelling(mut self, spelling: &str) -> Self {
        self.spelling = Some(spelling.to_string());
        self
    }

    pub fn with_declared(mut self, declared: &str) -> Self {
        self.declared = declared.to_string();
        self
    }

    pub fn new(
        name: impl Into<String>,
        qualifier: Option<String>,
        data_type: DataType,
        hidden: bool,
    ) -> Self {
        Self {
            name: name.into(),
            qualifier,
            data_type,
            hidden,
            join_key: None,
            spelling: None,
            declared: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scope {
    pub columns: Vec<ScopeColumn>,
}

impl Scope {
    pub fn empty_row() -> Self {
        Self::default()
    }

    pub fn merge(&self, other: &Self) -> Self {
        let mut columns = self.columns.clone();
        columns.extend(other.columns.iter().cloned());
        Self { columns }
    }

    pub fn resolve(&self, qualifier: Option<&str>, name: &str) -> Result<usize, DbError> {
        let mut matches = Vec::new();
        for (idx, column) in self.columns.iter().enumerate() {
            if column.name != name {
                continue;
            }
            if let Some(qualifier) = qualifier
                && column.qualifier.as_deref() != Some(qualifier)
            {
                continue;
            }
            matches.push(idx);
        }
        // Hidden columns (merged USING-key copies, internal identity) lose
        // ties against visible ones: the visible shape is what unqualified
        // resolution means. Several visible or several hidden matches stay
        // genuinely ambiguous.
        let visible: Vec<usize> = matches
            .iter()
            .copied()
            .filter(|index| !self.columns[*index].hidden)
            .collect();
        let effective = if visible.len() == 1 {
            &visible
        } else {
            &matches
        };
        if qualifier.is_some()
            && effective.len() == 1
            && self.columns[effective[0]].hidden
            && let Some(key) = self
                .columns
                .iter()
                .find(|c| c.name == name && !c.hidden && c.qualifier.is_none())
                .and_then(|c| c.join_key)
        {
            return Err(DbError::Rule(Rule::JoinColumnQualifier { natural: key }));
        }
        match effective.len() {
            0 => Err(DbError::ColumnNotFound(match qualifier {
                Some(q) => format!("{q}.{name}"),
                None => name.to_string(),
            })),
            1 => Ok(effective[0]),
            _ if qualifier.is_none() => Err(DbError::Rule(Rule::AmbiguousColumn(name.to_string()))),
            _ => Err(DbError::ColumnNotFound(format!(
                "ambiguous qualified column reference `{name}`"
            ))),
        }
    }

    pub fn column_meta(&self, include_hidden: bool) -> Vec<ColumnMeta> {
        self.columns
            .iter()
            .filter(|column| include_hidden || !column.hidden)
            .map(|column| ColumnMeta::new(column.name.clone(), column.data_type.clone(), true))
            .collect()
    }
}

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
    /// Declared `INVISIBLE`: omitted from `*` and columnless `INSERT`, but
    /// still resolvable by name.
    pub invisible: bool,
    /// Set on the common column a USING or NATURAL join exposes: a qualified
    /// reference to a key of such a join is an error. `true` for NATURAL.
    pub join_key: Option<bool>,
    /// The spelling the column was declared with, which MySQL shows as the
    /// heading of a `*` expansion. `name` stays the resolution key.
    pub spelling: Option<String>,
    /// MySQL `COLUMN_TYPE` (`year`, `tinyint`, `float`, …). Empty when the
    /// column has no declaration beyond [`DataType`].
    pub declared: String,
    /// Whether the rows of this scope can hold NULL here: the column allows
    /// it, or an outer join puts NULL where it has no match.
    pub nullable: bool,
    /// The column is NOT NULL only through its table's primary key.
    pub not_null_from_key: bool,
    /// How many query blocks out from the nearest enclosing one this column
    /// is, in the outer scope of a subquery. A nearer block hides the names
    /// of a farther one.
    pub depth: u16,
}

impl ScopeColumn {
    pub fn with_spelling(mut self, spelling: &str) -> Self {
        self.spelling = Some(spelling.to_string());
        self
    }

    pub fn with_nullable(mut self, nullable: bool) -> Self {
        self.nullable = nullable;
        self
    }

    pub fn with_invisible(mut self, invisible: bool) -> Self {
        self.invisible = invisible;
        self
    }

    pub fn with_not_null_from_key(mut self, not_null_from_key: bool) -> Self {
        self.not_null_from_key = not_null_from_key;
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
            invisible: false,
            join_key: None,
            spelling: None,
            declared: String::new(),
            nullable: true,
            not_null_from_key: false,
            depth: 0,
        }
    }
}

/// A FULLTEXT index visible to the binder, with the scope positions of its
/// columns in index key order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FulltextIndexScope {
    pub table_id: u32,
    pub index_id: u32,
    pub columns: Vec<usize>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scope {
    pub columns: Vec<ScopeColumn>,
    pub fulltext_indexes: Vec<FulltextIndexScope>,
}

impl Scope {
    pub fn empty_row() -> Self {
        Self::default()
    }

    /// The outer scope of a subquery written in this block: this block's
    /// columns, then those of the blocks around it.
    pub fn enclosed_by(mut self, enclosing: Option<&Self>) -> Self {
        if let Some(enclosing) = enclosing {
            self.columns
                .extend(enclosing.columns.iter().cloned().map(|mut column| {
                    column.depth += 1;
                    column
                }));
        }
        self
    }

    /// The columns of the nearest block of an outer scope.
    pub fn nearest_width(&self) -> usize {
        self.columns
            .iter()
            .take_while(|column| column.depth == 0)
            .count()
    }

    /// The values behind an outer scope: the current `row` of the nearest
    /// block and the values of the blocks around it.
    pub fn outer_values(
        &self,
        row: &[trixdb_core::Value],
        enclosing: &[trixdb_core::Value],
    ) -> Vec<trixdb_core::Value> {
        let own = self.nearest_width();
        let mut values = Vec::with_capacity(self.columns.len());
        values.extend(row.iter().take(own).cloned());
        values.resize(own, trixdb_core::Value::Null);
        values.extend_from_slice(enclosing);
        values
    }

    /// The columns of the side an outer join extends with NULL.
    pub fn null_extended(mut self) -> Self {
        for column in &mut self.columns {
            column.nullable = true;
            column.not_null_from_key = false;
        }
        self
    }

    /// The scope of the inputs whose columns are at `range`.
    pub fn columns_in(&self, range: std::ops::Range<usize>) -> Self {
        Self {
            fulltext_indexes: self
                .fulltext_indexes
                .iter()
                .filter(|index| index.columns.iter().all(|column| range.contains(column)))
                .cloned()
                .map(|mut index| {
                    for column in &mut index.columns {
                        *column -= range.start;
                    }
                    index
                })
                .collect(),
            columns: self.columns[range].to_vec(),
        }
    }

    pub fn merge(&self, other: &Self) -> Self {
        let offset = self.columns.len();
        let mut columns = self.columns.clone();
        columns.extend(other.columns.iter().cloned());
        let mut fulltext_indexes = self.fulltext_indexes.clone();
        fulltext_indexes.extend(other.fulltext_indexes.iter().cloned().map(|mut index| {
            for column in &mut index.columns {
                *column += offset;
            }
            index
        }));
        Self {
            columns,
            fulltext_indexes,
        }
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
        if let Some(nearest) = matches.iter().map(|index| self.columns[*index].depth).min() {
            matches.retain(|index| self.columns[*index].depth == nearest);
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
            .map(|column| {
                ColumnMeta::new(
                    column.name.clone(),
                    column.data_type.clone(),
                    column.nullable,
                )
                .with_not_null_from_key(column.not_null_from_key)
            })
            .collect()
    }
}

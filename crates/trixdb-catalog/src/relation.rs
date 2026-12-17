//! Typed virtual relations: the contract between a frontend's dictionary
//! providers and the engine that scans them (G14.D).
//!
//! A provider owns names, column shapes and row construction. The engine owns
//! what a provider may not reach into: the session, privilege decisions,
//! definition validity, compiled trigger headers and partition metadata on the
//! statement's cut. A scan also carries the columns the statement reads and the
//! equality filters its selection implies.

use std::collections::BTreeSet;
use std::sync::Arc;

use trixdb_core::{ColumnMeta, DbError, PartitionMeta, Row, Value};

use crate::catalog::{CatalogState, CheckDef, ProgramUnitDef, TableDef, ViewDef};
use crate::principal::ObjectRef;

/// The principal a restricted statement runs as.
#[derive(Debug, Clone, Copy)]
pub struct RelationSubject<'a> {
    pub id: u64,
    pub is_dba: bool,
    /// The user, `PUBLIC` and every role held directly or through roles.
    pub holders: &'a BTreeSet<u64>,
}

/// What a dictionary shows about one stored trigger.
#[derive(Debug, Clone)]
pub struct TriggerSummary {
    /// `BEFORE`, `AFTER` or `INSTEAD OF`; compound triggers show `COMPOUND`
    /// through `compound`.
    pub timing: &'static str,
    pub instead_of: bool,
    pub for_each_row: bool,
    pub compound: bool,
    pub before_statement: bool,
    pub before_row: bool,
    pub after_row: bool,
    pub after_statement: bool,
    pub fire_once: bool,
    /// `INSERT`, `UPDATE`, `DELETE` in declaration order.
    pub events: Vec<&'static str>,
    /// The `ON` object name parts.
    pub table: Vec<String>,
    pub new_alias: String,
    pub old_alias: String,
    pub when: Option<String>,
    pub body: String,
}

/// What the engine offers a provider while it opens a scan.
pub trait RelationHost {
    /// The session's user, or its schema when no user is named.
    fn user(&self) -> &str;
    fn current_schema(&self) -> &str;
    fn date_format(&self) -> Option<&str>;
    fn timestamp_format(&self) -> Option<&str>;
    /// The session zone in minutes east of UTC.
    fn time_zone_minutes(&self) -> i16;
    /// A recorded display-only session parameter.
    fn display_parameter(&self, name: &str) -> Option<&str>;
    /// The names and values of the MySQL system variables.
    fn system_variables(&self, global: bool) -> Vec<(String, String)>;
    /// `None` for the unrestricted embedded owner.
    fn subject(&self) -> Option<RelationSubject<'_>>;
    /// Whether the statement's rights make `object` visible.
    fn sees(&self, object: &ObjectRef) -> bool;
    fn view_is_valid(&self, view: &ViewDef) -> bool;
    fn unit_is_valid(&self, unit: &Arc<ProgramUnitDef>) -> bool;
    /// `None` when the stored source no longer parses.
    fn trigger_summary(&self, unit: &ProgramUnitDef) -> Option<TriggerSummary>;
    /// The table columns a check constraint reads.
    fn check_columns(&self, table: &TableDef, check: &CheckDef) -> Vec<String>;
    /// Partitions visible on the statement's snapshot.
    fn partitions(&self, table: u32) -> Result<Vec<PartitionMeta>, DbError>;
    /// Exact rows visible in `table` on the statement's snapshot, when the
    /// host can read them. Dictionary relations use this for table statistics.
    fn table_row_count(&self, _table: &TableDef) -> Result<Option<u64>, DbError> {
        Ok(None)
    }
}

/// `column IN (values)` implied by the selection, over a character column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnFilter {
    pub column: usize,
    /// Literals without trailing blanks.
    pub values: Vec<String>,
}

/// The part of a relation one statement reads. Pruning is one-sided: a
/// provider never drops a row the selection could accept, and the selection is
/// still applied above the scan.
#[derive(Debug, Clone, Default)]
pub struct RelationRequest {
    /// Columns the statement reads, by ordinal; `None` reads all of them.
    /// Unread columns are NULL in the produced rows.
    pub needed: Option<Vec<bool>>,
    pub filters: Vec<ColumnFilter>,
    /// Check privileges and shape without reading anything.
    pub explain_only: bool,
}

/// A request resolved against one relation's columns.
#[derive(Debug, Clone)]
pub struct BoundRequest {
    names: Vec<String>,
    request: RelationRequest,
}

impl RelationRequest {
    pub fn bind(self, columns: &[ColumnMeta]) -> BoundRequest {
        BoundRequest {
            names: columns.iter().map(|column| column.name.clone()).collect(),
            request: self,
        }
    }
}

impl BoundRequest {
    pub fn explain_only(&self) -> bool {
        self.request.explain_only
    }

    /// Whether the statement reads the column called `name`.
    pub fn needs(&self, name: &str) -> bool {
        match &self.request.needed {
            None => true,
            Some(needed) => self
                .names
                .iter()
                .position(|column| column == name)
                .is_none_or(|index| needed.get(index).copied().unwrap_or(true)),
        }
    }

    /// Whether a row whose column `name` holds `value` could be selected. A
    /// relation without that column, or without a filter on it, admits all.
    pub fn admits(&self, name: &str, value: &str) -> bool {
        self.request.filters.iter().all(|filter| {
            self.names.get(filter.column).map(String::as_str) != Some(name)
                || matches_filter(filter, value)
        })
    }

    /// Filter and project one full-width row.
    pub fn apply(&self, mut row: Row) -> Option<Row> {
        let rejected = self.request.filters.iter().any(|filter| {
            matches!(
                row.values.get(filter.column),
                Some(Value::Varchar(text)) if !matches_filter(filter, text)
            )
        });
        if rejected {
            return None;
        }
        if let Some(needed) = &self.request.needed {
            for (index, value) in row.values.iter_mut().enumerate() {
                if !needed.get(index).copied().unwrap_or(true) {
                    *value = Value::Null;
                }
            }
        }
        Some(row)
    }
}

fn matches_filter(filter: &ColumnFilter, text: &str) -> bool {
    let text = text.trim_end_matches(' ');
    filter.values.iter().any(|value| value == text)
}

/// One typed virtual relation.
pub trait VirtualRelation: Send + Sync {
    /// Column descriptors in schema order.
    fn columns(&self) -> Vec<ColumnMeta>;

    /// Check access and capture the objects the scan reads. Rows are produced
    /// by the returned cursor against the same catalog cut.
    fn open(
        &self,
        catalog: &CatalogState,
        host: &dyn RelationHost,
        request: RelationRequest,
    ) -> Result<Box<dyn RelationCursor>, DbError>;
}

/// Pull cursor over one opened relation. `catalog` is the cut the relation was
/// opened on. Rows come back filtered and projected.
pub trait RelationCursor: Send {
    fn next_row(&mut self, catalog: &CatalogState) -> Option<Row>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_prune_only_what_the_filter_rejects_and_blank_unread_columns() {
        let columns = ["OWNER", "TABLE_NAME"].map(|name| {
            ColumnMeta::new(name, trixdb_core::DataType::Varchar { max_len: None }, true)
        });
        let request = RelationRequest {
            needed: Some(vec![false, true]),
            filters: vec![ColumnFilter {
                column: 1,
                values: vec!["T".into()],
            }],
            explain_only: false,
        }
        .bind(&columns);
        assert!(request.admits("TABLE_NAME", "T  "));
        assert!(!request.admits("TABLE_NAME", "U"));
        assert!(request.admits("OWNER", "ANY"));
        assert!(!request.needs("OWNER"));
        let row = request
            .apply(Row::new(vec![
                Value::Varchar("A".into()),
                Value::Varchar("T".into()),
            ]))
            .expect("selected");
        assert_eq!(row.values, vec![Value::Null, Value::Varchar("T".into())]);
    }
}

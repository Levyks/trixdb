//! Binder-scope projection for catalog relations. Kept in the language layer
//! so `trixdb-catalog` owns only persisted schema records and has no dependency
//! on `trixdb-ir` (G08, G11.D).

use trixdb_catalog::{TableDef, ViewDef};
use trixdb_ir::{Scope, ScopeColumn};

pub trait CatalogScope {
    fn scope(&self, qualifier: Option<String>) -> Scope;
}

impl CatalogScope for TableDef {
    fn scope(&self, qualifier: Option<String>) -> Scope {
        Scope {
            columns: self
                .columns
                .iter()
                .map(|column| {
                    ScopeColumn::new(
                        column.name.clone(),
                        qualifier.clone().or_else(|| Some(self.name.clone())),
                        column.data_type.clone(),
                        column.hidden,
                    )
                    .with_spelling(column.display_spelling())
                    .with_declared(&column.declared)
                })
                .collect(),
        }
    }
}

impl CatalogScope for ViewDef {
    fn scope(&self, qualifier: Option<String>) -> Scope {
        Scope {
            columns: self
                .columns
                .iter()
                .map(|column| {
                    ScopeColumn::new(
                        column.name.clone(),
                        qualifier.clone().or_else(|| Some(self.name.clone())),
                        column.data_type.clone(),
                        false,
                    )
                    .with_spelling(column.display_spelling())
                    .with_declared(&column.declared)
                })
                .collect(),
        }
    }
}

//! Parser-independent binder-scope and stored-definition notes ports.

use trixdb_catalog::{IndexKind, TableDef, ViewDef};
use trixdb_ir::{FulltextIndexScope, Scope, ScopeColumn};

/// Projection of catalog relations into a binder scope.
pub trait CatalogScope {
    fn scope(&self, qualifier: Option<String>) -> Scope;
}

impl CatalogScope for TableDef {
    fn scope(&self, qualifier: Option<String>) -> Scope {
        let fulltext_indexes = self
            .indexes
            .iter()
            .filter(|index| index.kind == IndexKind::Fulltext)
            .map(|index| FulltextIndexScope {
                table_id: self.id,
                index_id: index.id,
                columns: index
                    .columns
                    .iter()
                    .map(|column| column.column_idx)
                    .collect(),
            })
            .collect();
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
                    .with_invisible(column.invisible)
                    .with_nullable(column.nullable)
                    .with_not_null_from_key(column.not_null_from_key)
                })
                .collect(),
            fulltext_indexes,
        }
    }
}

impl CatalogScope for ViewDef {
    fn scope(&self, qualifier: Option<String>) -> Scope {
        Scope {
            fulltext_indexes: Vec::new(),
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
                    .with_nullable(column.nullable)
                })
                .collect(),
        }
    }
}

/// A sink for the stored-definition frame of a bind failure.
pub trait DefinitionNotes {
    fn note_definition(
        &self,
        definition: std::fmt::Arguments<'_>,
        sql: &str,
        dialect: trixdb_core::Dialect,
        error: trixdb_core::DbError,
    ) -> trixdb_core::DbError;
}

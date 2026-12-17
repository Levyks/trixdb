//! Statement-snapshot rows behind MySQL `MATCH ... AGAINST` on FULLTEXT
//! indexes. The index is logical: this module reads the indexed columns of
//! every row through the statement's frozen view when a query demands the
//! corpus.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use trixdb_catalog::{CatalogState, IndexKind};
use trixdb_core::cancel::Cancel;
use trixdb_core::{DbError, PartitionMeta, Value};
use trixdb_ir::access::AccessPath;
use trixdb_ir::mysql::{FulltextCorpus, FulltextSource};
use trixdb_storage::{FrozenReadView, Storage};

#[derive(Clone)]
pub(crate) struct SqlFulltextSource {
    storage: Option<Storage>,
    catalog: Arc<CatalogState>,
    frozen: Arc<FrozenReadView>,
    cancel: Cancel,
    cache: Arc<Mutex<HashMap<(u32, u32), Arc<FulltextCorpus>>>>,
}

impl std::fmt::Debug for SqlFulltextSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlFulltextSource")
            .field("cached", &self.cache.lock().map_or(0, |cache| cache.len()))
            .finish()
    }
}

impl SqlFulltextSource {
    pub(crate) fn new(
        storage: Option<Storage>,
        catalog: Arc<CatalogState>,
        frozen: Arc<FrozenReadView>,
        cancel: Cancel,
    ) -> Self {
        Self {
            storage,
            catalog,
            frozen,
            cancel,
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl FulltextSource for SqlFulltextSource {
    fn corpus(&self, table: u32, index: u32) -> Result<Arc<FulltextCorpus>, DbError> {
        if let Some(found) = self
            .cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&(table, index))
            .cloned()
        {
            return Ok(found);
        }
        let definition = self
            .catalog
            .table_by_id(table)
            .ok_or_else(|| DbError::Internal("FULLTEXT table is not in the catalog cut".into()))?;
        let fulltext = definition
            .indexes
            .iter()
            .find(|candidate| candidate.id == index && candidate.kind == IndexKind::Fulltext)
            .ok_or_else(|| DbError::Mysql {
                code: 1191,
                message: "Can't find FULLTEXT index matching the column list".into(),
            })?;
        let partitions = if definition.partition.is_none() {
            vec![PartitionMeta {
                id: 0,
                name: "P0".into(),
                low_bound: i64::MIN,
                high_bound: i64::MAX,
            }]
        } else {
            let storage = self
                .storage
                .as_ref()
                .ok_or_else(|| DbError::Unsupported("full-text search requires storage".into()))?;
            let txn = storage.begin()?;
            trixdb_executor::partitions_for_scan(&txn, &self.catalog, &definition, &[], None)?
        };
        let mut needed = vec![false; definition.columns.len()];
        for column in &fulltext.columns {
            if let Some(slot) = needed.get_mut(column.column_idx) {
                *slot = true;
            }
        }
        let rows = trixdb_executor::scan_table_rows(
            &self.frozen,
            &definition,
            &partitions,
            &AccessPath::Full,
            Some(&needed),
            None,
            &self.cancel,
        )?;
        let documents: Vec<Vec<Value>> = rows
            .into_iter()
            .map(|row| {
                fulltext
                    .columns
                    .iter()
                    .map(|column| {
                        row.values
                            .get(column.column_idx)
                            .cloned()
                            .unwrap_or(Value::Null)
                    })
                    .collect()
            })
            .collect();
        let corpus = Arc::new(FulltextCorpus::from_rows(documents));
        self.cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((table, index), Arc::clone(&corpus));
        Ok(corpus)
    }
}

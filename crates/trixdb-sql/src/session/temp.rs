//! Global temporary tables keep rows private to one session. Rows never reach
//! shared storage: each commit takes them out of the write buffer, and the
//! session puts the preserved ones back into its next transaction.

use std::collections::{BTreeMap, BTreeSet};

use trixdb_storage::{ConflictKey, Transaction, WriteOp};

use super::*;
use crate::catalog::TempTableScope;

pub(super) type TempRows = std::collections::BTreeMap<trixdb_storage::ConflictKey, Vec<u8>>;

impl Session {
    /// Make the rows this session preserved visible to a new transaction.
    pub(super) fn restore_temp_rows(&mut self) {
        if self.core.temp_rows.is_empty() {
            return;
        }
        // Rows of a table dropped since they were written are discarded.
        let catalog = self.engine.inner.catalog.pin();
        let tables: BTreeSet<u32> = catalog.temporary_tables().map(|(id, _)| id).collect();
        self.core.temp_rows.retain(|(_, key), _| {
            key.first_chunk::<4>()
                .is_some_and(|id| tables.contains(&u32::from_be_bytes(*id)))
        });
        if let Some(txn) = self.txn_manager.txn.as_mut() {
            for ((partition, key), value) in &self.core.temp_rows {
                txn.put(*partition, key.clone(), value.clone());
            }
        }
    }

    /// Remove every temporary table write from `txn` before it commits and
    /// return the rows the session preserves if the commit succeeds.
    pub(super) fn take_temp_writes(&self, txn: &mut Transaction) -> TempRows {
        let mut preserved = self.core.temp_rows.clone();
        let mut tables: BTreeMap<u32, TempTableScope> =
            self.engine.inner.catalog.pin().temporary_tables().collect();
        if let Some(pinned) = &self.txn_manager.pinned_catalog {
            tables.extend(pinned.temporary_tables());
        }
        for (table_id, scope) in tables {
            // Every row, index and guard key of a table starts with its id.
            let start_key = table_id.to_be_bytes().to_vec();
            let end_key = (table_id + 1).to_be_bytes().to_vec();
            let start: ConflictKey = (0, start_key.clone());
            let end: ConflictKey = (0, end_key.clone());
            let context = txn.context_mut();
            let keys: Vec<Vec<u8>> = context
                .write_buf
                .get(&0)
                .map(|part| {
                    part.range(start_key..end_key)
                        .map(|(key, _)| key.clone())
                        .collect()
                })
                .unwrap_or_default();
            if !keys.is_empty() {
                let overlay = std::sync::Arc::make_mut(&mut context.write_buf);
                for key in keys {
                    let Some(write) = overlay.get_mut(&0).and_then(|part| part.remove(&key)) else {
                        continue;
                    };
                    match write {
                        WriteOp::Put(value) if scope == TempTableScope::PreserveRows => {
                            preserved.insert((0, key), value);
                        }
                        _ => {
                            preserved.remove(&(0, key));
                        }
                    }
                }
                if overlay.get(&0).is_some_and(|part| part.is_empty()) {
                    overlay.remove(&0);
                }
            }
            context
                .conflict_keys
                .retain(|key| *key < start || *key >= end);
        }
        preserved
    }
}

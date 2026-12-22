//! Reading a table by the keys a semi-join found, instead of whole.

use std::sync::{Arc, OnceLock};

use trixdb_catalog::{IndexDef, TableDef};
use trixdb_core::cancel::Cancel;
use trixdb_core::{DbError, PartitionId, Value};
use trixdb_ir::access::AccessPath;
use trixdb_ir::controls::PlanInstrumentation;
use trixdb_ir::expr::{BoundExpr, ExprKind};
use trixdb_ir::spec::JoinType;
use trixdb_storage::{FrozenReadView, Visit, key_codec};

use crate::physical::{PhysicalPlan, PhysicalScanSpec};
use crate::scan::{CoveringLayout, IndexEntries, KeyAccess, analyze_covering, index_column_types};
use crate::volcano::OuterIndex;

/// Outer rows a semi-join just reads: looking for fewer cannot pay.
const FEW_ROWS: u64 = 512;
/// Rows of a scan one lookup by key costs.
const ROWS_PER_LOOKUP: u64 = 8;
/// Rows of a scan it costs to read an index entry and put it in row order.
const ROWS_PER_ENTRY: u64 = 2;

/// The keys a scan of a whole table was left with after it was planned. Set
/// before the scan yields its first row, or never.
#[derive(Clone, Default)]
pub struct Narrowed(Arc<OnceLock<KeyAccess>>);

impl Narrowed {
    pub(crate) fn take(self) -> Option<KeyAccess> {
        match Arc::try_unwrap(self.0) {
            Ok(set) => set.into_inner(),
            Err(shared) => shared.get().cloned(),
        }
    }
}

/// How rows of the outer table are found by the values of one column.
enum Lookup {
    /// The column is the whole primary key.
    Row,
    /// The column leads the primary key.
    RowPrefix,
    /// With how to take the rows from the entries alone, if they hold all that
    /// is read of the table.
    Index(IndexDef, Option<Arc<CoveringLayout>>),
}

/// The outer table of a semi-join, read whole unless its keys turn out few.
pub(crate) struct KeyedOuter {
    read: Arc<FrozenReadView>,
    table: Arc<TableDef>,
    partition: PartitionId,
    column: usize,
    lookup: Lookup,
    keys: Narrowed,
    instr: Option<Arc<PlanInstrumentation>>,
    cancel: Cancel,
}

/// The scan whose rows `column` of `plan` comes from, if dropping a row of it
/// drops exactly the output rows made from it.
fn driving_scan(plan: &mut PhysicalPlan, column: usize) -> Option<(&mut PhysicalScanSpec, usize)> {
    match plan {
        PhysicalPlan::Scan(spec) => Some((spec, column)),
        PhysicalPlan::Filter { input, .. } | PhysicalPlan::SemiJoin { input, .. } => {
            driving_scan(input, column)
        }
        PhysicalPlan::Project { input, exprs, .. } => match exprs.get(column)?.node() {
            ExprKind::Column { index, .. } => driving_scan(input, *index),
            _ => None,
        },
        PhysicalPlan::LookupJoin { left, .. } | PhysicalPlan::IndexedNestedLoop { left, .. } => {
            (column < left.output_schema().len())
                .then(|| driving_scan(left, column))
                .flatten()
        }
        PhysicalPlan::HashJoin {
            left,
            join_type: JoinType::Inner | JoinType::Left,
            ..
        } => (column < left.output_schema().len())
            .then(|| driving_scan(left, column))
            .flatten(),
        _ => None,
    }
}

impl KeyedOuter {
    /// Find a probe that is an indexed column of a table `input` reads whole,
    /// and prepare that scan to be narrowed. Returns the probe's position.
    pub(crate) fn find(
        input: &mut PhysicalPlan,
        probes: &[BoundExpr],
        read: &Arc<FrozenReadView>,
        instr: Option<&Arc<PlanInstrumentation>>,
        cancel: &Cancel,
    ) -> Option<(usize, Self)> {
        if instr.is_some_and(|instr| {
            instr.controls.force_base_scan || instr.controls.disable_join_lookup
        }) {
            return None;
        }
        probes.iter().enumerate().find_map(|(position, probe)| {
            let ExprKind::Column { index, .. } = probe.node() else {
                return None;
            };
            let (scan, column) = driving_scan(input, *index)?;
            let [partition] = scan.partitions.as_slice() else {
                return None;
            };
            if !matches!(scan.path, AccessPath::Full)
                || scan.table.partition.is_some()
                || scan.narrowed.is_some()
            {
                return None;
            }
            let table = &scan.table;
            let lookup = if table.primary_key == [column] {
                Lookup::Row
            } else if table.primary_key.first() == Some(&column) {
                Lookup::RowPrefix
            } else {
                let full = instr.is_some_and(|instr| instr.controls.full_decode);
                let needed = scan.needed_columns.as_deref().filter(|_| !full);
                let mut found = None;
                for index in table.usable_indexes() {
                    if index.columns.first().map(|first| first.column_idx) != Some(column) {
                        continue;
                    }
                    let layout = analyze_covering(
                        table,
                        index,
                        &index_column_types(table, index),
                        needed,
                        scan.output_reachable.as_deref(),
                    );
                    if layout.is_some() || found.is_none() {
                        let covers = layout.is_some();
                        found = Some((index, layout));
                        if covers {
                            break;
                        }
                    }
                }
                let (index, layout) = found?;
                Lookup::Index(index.clone(), layout.map(Arc::new))
            };
            let keys = Narrowed::default();
            let outer = Self {
                read: Arc::clone(read),
                table: Arc::clone(table),
                partition: partition.id,
                column,
                lookup,
                keys: keys.clone(),
                instr: instr.cloned(),
                cancel: cancel.clone(),
            };
            scan.narrowed = Some(keys);
            Some((position, outer))
        })
    }

    fn rows(&self) -> Result<Option<u64>, DbError> {
        let (start, end) = key_codec::row_range(self.table.id);
        self.read.estimate_range(self.partition, &start, &end)
    }

    /// The entries the index holds under `prefixes` in the order of their
    /// rows, unless there are more than `most`.
    fn entries(
        &self,
        index: &IndexDef,
        layout: &Arc<CoveringLayout>,
        prefixes: &[Vec<u8>],
        most: u64,
    ) -> Result<Option<IndexEntries>, DbError> {
        /// An entry, where its row's key starts, and the first bytes of that.
        struct Found {
            head: u64,
            start: usize,
            row: usize,
            end: usize,
        }
        let columns = index_column_types(&self.table, index);
        let mut arena = Vec::new();
        let mut found = Vec::new();
        for (count, prefix) in prefixes.iter().enumerate() {
            if count.is_multiple_of(256) {
                self.cancel.check()?;
            }
            let Some(end) = key_codec::prefix_successor(prefix) else {
                continue;
            };
            self.read
                .scan_visit(self.partition, prefix, &end, &mut |entry, _| {
                    let suffix = trixdb_rowstore::keyutil::index_key_pk_suffix_slice(
                        entry,
                        self.table.id,
                        index.id,
                        &columns,
                    )?;
                    let mut head = [0; 8];
                    let len = suffix.len().min(8);
                    head[..len].copy_from_slice(&suffix[..len]);
                    let start = arena.len();
                    arena.extend_from_slice(entry);
                    found.push(Found {
                        head: u64::from_be_bytes(head),
                        start,
                        row: arena.len() - suffix.len(),
                        end: arena.len(),
                    });
                    Ok(if found.len() as u64 > most {
                        Visit::Stop
                    } else {
                        Visit::Continue
                    })
                })?;
            if found.len() as u64 > most {
                return Ok(None);
            }
        }
        found.sort_unstable_by(|a, b| {
            a.head
                .cmp(&b.head)
                .then_with(|| arena[a.row..a.end].cmp(&arena[b.row..b.end]))
        });
        Ok(Some(IndexEntries {
            index: index.clone(),
            index_columns: columns,
            layout: Arc::clone(layout),
            spans: found.iter().map(|entry| (entry.start, entry.end)).collect(),
            arena,
        }))
    }

    /// The row keys the index holds under `prefixes`, unless there are more
    /// than `most`.
    fn row_keys(
        &self,
        index: &IndexDef,
        prefixes: &[Vec<u8>],
        most: u64,
    ) -> Result<Option<Vec<Vec<u8>>>, DbError> {
        let columns = index_column_types(&self.table, index);
        let mut keys = Vec::new();
        for (count, prefix) in prefixes.iter().enumerate() {
            if count.is_multiple_of(256) {
                self.cancel.check()?;
            }
            let Some(end) = key_codec::prefix_successor(prefix) else {
                continue;
            };
            self.read
                .scan_visit(self.partition, prefix, &end, &mut |entry, _| {
                    let suffix = trixdb_rowstore::keyutil::index_key_pk_suffix_slice(
                        entry,
                        self.table.id,
                        index.id,
                        &columns,
                    )?;
                    keys.push(trixdb_rowstore::keyutil::row_key_for_pk_suffix(
                        self.table.id,
                        suffix,
                    ));
                    Ok(if keys.len() as u64 > most {
                        Visit::Stop
                    } else {
                        Visit::Continue
                    })
                })?;
            if keys.len() as u64 > most {
                return Ok(None);
            }
        }
        keys.sort_unstable();
        keys.dedup();
        Ok(Some(keys))
    }
}

impl OuterIndex for KeyedOuter {
    fn lookups_worth(&self) -> Result<Option<usize>, DbError> {
        Ok(self
            .rows()?
            .filter(|rows| *rows > FEW_ROWS)
            .map(|rows| (rows / ROWS_PER_LOOKUP) as usize))
    }

    fn narrow(self: Box<Self>, values: Vec<Value>) -> Result<(), DbError> {
        let column = &self.table.columns[self.column];
        let (base, desc) = match &self.lookup {
            Lookup::Row | Lookup::RowPrefix => (key_codec::row_prefix(self.table.id), false),
            Lookup::Index(index, _) => (
                key_codec::index_prefix(self.table.id, index.id),
                index.columns[0].desc,
            ),
        };
        let mut prefixes: Vec<Vec<u8>> = values
            .iter()
            // A value the column cannot hold is in none of its rows.
            .filter_map(|value| column.probe_key(value))
            .map(|value| {
                let mut key = base.clone();
                key_codec::encode_composite_key_into(
                    std::slice::from_ref(&value),
                    &[desc],
                    &mut key,
                );
                key
            })
            .collect();
        prefixes.sort_unstable();
        prefixes.dedup();
        let access = match &self.lookup {
            Lookup::Row => KeyAccess::Points { keys: prefixes },
            Lookup::RowPrefix => KeyAccess::RowRanges {
                ranges: prefixes
                    .into_iter()
                    .filter_map(|start| Some((key_codec::prefix_successor(&start)?, start)))
                    .map(|(end, start)| (start, end))
                    .collect(),
            },
            Lookup::Index(index, Some(layout)) => {
                let most = self.rows()?.unwrap_or(0) / ROWS_PER_ENTRY;
                match self.entries(index, layout, &prefixes, most)? {
                    Some(entries) => {
                        if let Some(instr) = &self.instr {
                            instr.stats.count(&instr.stats.covering_index_scans, 1);
                        }
                        KeyAccess::IndexEntries(entries)
                    }
                    None => return Ok(()),
                }
            }
            Lookup::Index(index, None) => {
                let most = self.rows()?.unwrap_or(0) / ROWS_PER_LOOKUP * 2;
                match self.row_keys(index, &prefixes, most)? {
                    Some(keys) => KeyAccess::Points { keys },
                    None => return Ok(()),
                }
            }
        };
        if let Some(instr) = &self.instr {
            instr.stats.count(&instr.stats.narrowed_scans, 1);
        }
        // Nothing else sets it: the scan it belongs to has this one owner.
        let _ = self.keys.0.set(access);
        Ok(())
    }
}

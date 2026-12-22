//! The inner side of an indexed nested-loop join. The join loop lives in
//! [`crate::volcano::IndexedNestedLoopExec`]; this type is the access it calls
//! for every distinct outer key, over probe shapes decided by planning.

use std::sync::Arc;

use trixdb_catalog::{IndexDef, TableDef};
use trixdb_core::{DataType, DbError, PartitionMeta, PartitionSpec, Value};
use trixdb_ir::access::{AccessPath, KeyBound, ProbeShape};
use trixdb_ir::controls::PlanInstrumentation;
use trixdb_storage::{FrozenReadView, key_codec};

use crate::read_ahead::ReadAhead;
use crate::scan::{
    CoveringLayout, KeyAccess, LazyScan, analyze_covering, encode_access, index_column_types,
};
use crate::volcano::{SWEEP_SKIPS_PER_KEY, add_matches};

/// A probe shape with what is invariant across its probes resolved once.
enum Probe {
    Point { positions: Vec<usize> },
    PrimaryPrefix { positions: Vec<usize> },
    IndexEq(IndexProbe),
}

struct IndexProbe {
    index: IndexDef,
    /// Position of the leading index column in the join's key values.
    position: usize,
    prefix: Vec<u8>,
    index_columns: Vec<(trixdb_core::DataType, bool)>,
    covering: Option<Arc<CoveringLayout>>,
}

pub struct ScanInlAccess {
    read: Arc<FrozenReadView>,
    table: Arc<TableDef>,
    partitions: Vec<PartitionMeta>,
    /// An interval partition key supplied by the outer row, when available.
    partition_key_position: Option<(usize, usize)>,
    /// None means all statically selected partitions. Some(None) means the
    /// outer key falls in a missing interval bucket.
    active_partition: Option<Option<PartitionMeta>>,
    primary_bounds: (Option<KeyBound>, Option<KeyBound>),
    probes: Vec<Probe>,
    needed_columns: Option<Vec<bool>>,
    instr: Option<Arc<PlanInstrumentation>>,
    /// The rows after those of the last probe by a primary key prefix, when
    /// there is one partition to read them from.
    ahead: Option<Box<ReadAhead>>,
    /// The last probe, kept with its scan so the next probe re-aims both.
    spare_probe: Option<Box<ScanProbe>>,
    /// A probe's primary key values, reused.
    key_scratch: Vec<Value>,
    /// An index probe's range bounds, reused.
    start_scratch: Vec<u8>,
    end_scratch: Vec<u8>,
    count_keys: Vec<u8>,
}

struct ScanProbe {
    /// Present while the probe is handed out, unless `ahead` serves it.
    scan: Option<LazyScan>,
    ahead: Option<Box<ReadAhead>>,
}

impl crate::volcano::RowProbe for ScanProbe {
    fn next_row_into(&mut self, out: &mut Vec<Value>) -> Result<bool, DbError> {
        if let Some(ahead) = &mut self.ahead {
            return ahead.next_row_into(out);
        }
        self.scan
            .as_mut()
            .expect("an open probe has its scan")
            .next_row_into(out)
    }

    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any + Send> {
        self
    }
}

impl ScanInlAccess {
    /// `shapes` are tried in order for every probe; a probe none applies to
    /// reads every row, which the join filters.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        read: Arc<FrozenReadView>,
        table: Arc<TableDef>,
        partitions: Vec<PartitionMeta>,
        shapes: Vec<ProbeShape>,
        primary_bounds: (Option<KeyBound>, Option<KeyBound>),
        right_keys: &[usize],
        needed_columns: Option<Vec<bool>>,
        output_reachable: &[bool],
        instr: Option<Arc<PlanInstrumentation>>,
    ) -> Result<Self, DbError> {
        let needed_columns =
            needed_columns.filter(|_| !instr.as_ref().is_some_and(|i| i.controls.full_decode));
        let probes = shapes
            .into_iter()
            .map(|shape| {
                Ok(match shape {
                    ProbeShape::Point { positions } => Probe::Point { positions },
                    ProbeShape::PrimaryPrefix { positions } => Probe::PrimaryPrefix { positions },
                    ProbeShape::IndexEq { index_id, position } => {
                        let index = table
                            .physical_indexes()
                            .find(|index| index.id == index_id)
                            .ok_or_else(|| {
                                DbError::Internal(format!("probe names unknown index {index_id}"))
                            })?
                            .clone();
                        let index_columns = index_column_types(&table, &index);
                        let covering = analyze_covering(
                            &table,
                            &index,
                            &index_columns,
                            needed_columns.as_deref(),
                            Some(output_reachable),
                        )
                        .map(Arc::new);
                        Probe::IndexEq(IndexProbe {
                            prefix: key_codec::index_prefix(table.id, index.id),
                            index,
                            position,
                            index_columns,
                            covering,
                        })
                    }
                })
            })
            .collect::<Result<Vec<_>, DbError>>()?;
        let partition_key_position = match &table.partition {
            _ if instr.as_ref().is_some_and(|i| i.controls.disable_pruning) => None,
            Some(PartitionSpec::Interval { column_idx, .. }) => right_keys
                .iter()
                .position(|column| column == column_idx)
                .map(|position| (*column_idx, position)),
            _ => None,
        };
        let ahead = match partitions.as_slice() {
            [partition]
                if partition_key_position.is_none()
                    && matches!(probes.first(), Some(Probe::PrimaryPrefix { .. })) =>
            {
                Some(Box::new(ReadAhead::new(
                    Arc::clone(&read),
                    partition.id,
                    needed_columns.clone(),
                    instr.clone(),
                    key_codec::row_prefix_end(table.id),
                )))
            }
            _ => None,
        };
        Ok(Self {
            ahead,
            read,
            table,
            partitions,
            partition_key_position,
            active_partition: None,
            primary_bounds,
            probes,
            needed_columns,
            instr,
            spare_probe: None,
            key_scratch: Vec::new(),
            start_scratch: Vec::new(),
            end_scratch: Vec::new(),
            count_keys: Vec::new(),
        })
    }

    /// The leading run of primary-key values among `positions` that convert.
    fn primary_key_values(&self, positions: &[usize], key_values: &[Value]) -> Vec<Value> {
        self.table
            .primary_key
            .iter()
            .zip(positions)
            .map_while(|(column, position)| {
                self.table.columns[*column].probe_key(&key_values[*position])
            })
            .collect()
    }

    fn scan(&self, access: KeyAccess, covering: Option<Arc<CoveringLayout>>) -> LazyScan {
        let partitions = match &self.active_partition {
            Some(partition) => partition.iter().cloned().collect(),
            None => self.partitions.clone(),
        };
        LazyScan::from_access(
            Arc::clone(&self.read),
            Arc::clone(&self.table),
            partitions,
            access,
            false,
            self.needed_columns.clone(),
            self.instr.clone(),
            covering,
        )
    }

    /// Serve the probe from the rows read ahead, if its key is one they are
    /// kept by.
    fn aim_ahead(&mut self, key_values: &[Value]) -> Result<Option<Box<ReadAhead>>, DbError> {
        let Some(mut ahead) = self.ahead.take() else {
            return Ok(None);
        };
        if let Some(Probe::PrimaryPrefix { positions }) = self.probes.first() {
            let values = &mut self.key_scratch;
            values.clear();
            values.extend(self.table.primary_key.iter().zip(positions).map_while(
                |(column, position)| self.table.columns[*column].probe_key(&key_values[*position]),
            ));
            if values.len() == positions.len() {
                let (start, end) = (&mut self.start_scratch, &mut self.end_scratch);
                key_codec::row_key_into(self.table.id, values, start);
                if !key_codec::prefix_successor_into(start, end) {
                    *end = key_codec::row_prefix_end(self.table.id);
                }
                if let (None, None) = &self.primary_bounds {
                    ahead.aim(start, end)?;
                    return Ok(Some(ahead));
                }
                let path = AccessPath::PrimaryRange {
                    prefix: std::mem::take(values),
                    lower: self.primary_bounds.0.clone(),
                    upper: self.primary_bounds.1.clone(),
                };
                if let KeyAccess::RowRange { start, end } = encode_access(&self.table, &path)? {
                    ahead.aim(&start, &end)?;
                    return Ok(Some(ahead));
                }
            }
        }
        self.ahead = Some(ahead);
        Ok(None)
    }

    fn build_probe(
        &mut self,
        key_values: &[Value],
        mut spare: Option<LazyScan>,
    ) -> Result<LazyScan, DbError> {
        self.active_partition = None;
        if self.partition_key_position.is_some() {
            // A recycled scan retains its former partition selection, even
            // when this key cannot be converted and we fall back to all.
            spare = None;
        }
        if let Some((column, position)) = self.partition_key_position
            && let Some(Value::Timestamp(timestamp)) =
                self.table.columns[column].probe_key(&key_values[position])
        {
            self.active_partition =
                Some(PartitionMeta::containing_timestamp(&self.partitions, timestamp).cloned());
            if let Some(instr) = &self.instr {
                let selected =
                    usize::from(self.active_partition.as_ref().is_some_and(Option::is_some));
                instr.stats.count(
                    &instr.stats.partitions_pruned,
                    self.partitions.len().saturating_sub(selected) as u64,
                );
            }
        }
        for probe in &self.probes {
            match probe {
                Probe::Point { positions } => {
                    let values = &mut self.key_scratch;
                    values.clear();
                    values.extend(self.table.primary_key.iter().zip(positions).map_while(
                        |(column, position)| {
                            self.table.columns[*column].probe_key(&key_values[*position])
                        },
                    ));
                    if values.len() == positions.len() {
                        // The previous probe's point scan is re-aimed in place.
                        if let Some(mut scan) = spare.take_if(|scan| scan.reads_point()) {
                            scan.reset_point(|key| {
                                key_codec::row_key_into(self.table.id, values, key)
                            })?;
                            return Ok(scan);
                        }
                        let key = key_codec::row_key(self.table.id, values);
                        return Ok(self.scan(KeyAccess::Point { key }, None));
                    }
                }
                Probe::PrimaryPrefix { positions } => {
                    let prefix = self.primary_key_values(positions, key_values);
                    if !prefix.is_empty() {
                        let path = AccessPath::PrimaryRange {
                            lower: (prefix.len() == positions.len())
                                .then(|| self.primary_bounds.0.clone())
                                .flatten(),
                            upper: (prefix.len() == positions.len())
                                .then(|| self.primary_bounds.1.clone())
                                .flatten(),
                            prefix,
                        };
                        return Ok(self.scan(encode_access(&self.table, &path)?, None));
                    }
                }
                Probe::IndexEq(probe) => {
                    let column = &self.table.columns[probe.index.columns[0].column_idx];
                    let Some(value) = column.probe_key(&key_values[probe.position]) else {
                        continue;
                    };
                    // The bounds are built in buffers this access keeps.
                    let start = &mut self.start_scratch;
                    start.clear();
                    start.extend_from_slice(&probe.prefix);
                    key_codec::encode_key_component_into(
                        &value,
                        probe.index.columns[0].desc,
                        start,
                    );
                    let end = &mut self.end_scratch;
                    if !key_codec::prefix_successor_into(start, end) {
                        *end = key_codec::row_prefix_end(self.table.id);
                    }
                    // The exhausted scan of this index resets to the new
                    // range in place: no construction, no allocation.
                    if let Some(mut scan) = spare.take_if(|scan| scan.walks_index(probe.index.id)) {
                        scan.reset_index_range(start, end)?;
                        return Ok(scan);
                    }
                    let (start, end) = (start.clone(), end.clone());
                    let access = KeyAccess::IndexRange {
                        index: probe.index.clone(),
                        start,
                        end,
                        index_columns: probe.index_columns.clone(),
                    };
                    return Ok(self.scan(access, probe.covering.clone()));
                }
            }
        }
        let access = encode_access(&self.table, &AccessPath::Full)?;
        Ok(self.scan(access, None))
    }
}

impl crate::volcano::InlAccess for ScanInlAccess {
    fn open(&mut self, key_values: &[Value]) -> Result<Box<dyn crate::volcano::RowProbe>, DbError> {
        let mut probe = self.spare_probe.take().unwrap_or_else(|| {
            Box::new(ScanProbe {
                scan: None,
                ahead: None,
            })
        });
        probe.ahead = self.aim_ahead(key_values)?;
        if probe.ahead.is_some() {
            return Ok(probe);
        }
        let spare = probe.scan.take();
        probe.scan = Some(self.build_probe(key_values, spare)?);
        Ok(probe)
    }

    fn runs_ahead(&self) -> bool {
        self.ahead.as_ref().is_some_and(|ahead| ahead.pays())
    }

    fn recycle(&mut self, probe: Box<dyn crate::volcano::RowProbe>) {
        let any = probe.into_any();
        if let Ok(mut probe) = any.downcast::<ScanProbe>() {
            if let Some(ahead) = probe.ahead.take() {
                self.ahead = Some(ahead);
            }
            self.spare_probe = Some(probe);
        }
    }

    fn count_index_groups(
        &mut self,
        groups: &mut std::collections::VecDeque<(Vec<Value>, Vec<Value>, Vec<usize>)>,
        cancel: &trixdb_core::cancel::Cancel,
    ) -> Result<u64, DbError> {
        // Only a single-key probe of a secondary index counts entries; a
        // leading primary-key join probes rows, not index entries.
        let Some(Probe::IndexEq(probe)) = self.probes.first() else {
            return Ok(0);
        };
        let column = &self.table.columns[probe.index.columns[0].column_idx];
        if groups.front().is_none_or(|group| group.0.len() != 1)
            || matches!(column.data_type, DataType::Float64)
            || self.partitions.len() != 1
        {
            return Ok(0);
        }
        let first_desc = probe.index.columns[0].desc;
        // Encoded targets live in one buffer: (start, end, multiplicity).
        self.count_keys.clear();
        let mut targets: Vec<(usize, usize, usize)> = Vec::with_capacity(groups.len());
        let arena = &mut self.count_keys;
        groups.retain(|(key_values, _, positions)| {
            let Some(converted) = column.probe_key(&key_values[probe.position]) else {
                return true;
            };
            let start = arena.len();
            arena.extend_from_slice(&probe.prefix);
            arena.extend_from_slice(&key_codec::encode_key_component(&converted, first_desc));
            targets.push((start, arena.len(), positions.len()));
            false
        });
        if targets.is_empty() {
            return Ok(0);
        }
        let arena = &self.count_keys;
        targets.sort_unstable_by(|a, b| arena[a.0..a.1].cmp(&arena[b.0..b.1]));
        let target =
            |i: usize, targets: &[(usize, usize, usize)]| &arena[targets[i].0..targets[i].1];
        let partition = self.partitions[0].id;
        let table_end = || key_codec::row_prefix_end(self.table.id);
        let mut total = 0u64;
        let mut visited = 0u64;
        let visit = |visited: &mut u64| -> Result<(), DbError> {
            *visited += 1;
            if visited.is_multiple_of(256) {
                cancel.check()?;
            }
            Ok(())
        };

        // Sweep: `next` is the first target not yet fully counted.
        let mut next = 0usize;
        let mut matches = 0u64;
        let mut gave_up = false;
        if targets.len() > 1 {
            let budget = targets.len() as u64 * SWEEP_SKIPS_PER_KEY;
            let mut skipped = 0u64;
            let last = target(targets.len() - 1, &targets);
            let end = key_codec::prefix_successor(last).unwrap_or_else(table_end);
            if let Some(instr) = &self.instr {
                instr.stats.count(&instr.stats.scan_visit_calls, 1);
            }
            let mut failed = None;
            self.read
                .scan_visit(partition, target(0, &targets), &end, &mut |key, _| {
                    visit(&mut visited)?;
                    while next < targets.len() {
                        let wanted = target(next, &targets);
                        if key.starts_with(wanted) {
                            matches += 1;
                            return Ok(trixdb_storage::Visit::Continue);
                        }
                        if key < wanted {
                            break;
                        }
                        if let Err(error) =
                            add_matches(total, targets[next].2, matches).map(|sum| total = sum)
                        {
                            failed = Some(error);
                            return Ok(trixdb_storage::Visit::Stop);
                        }
                        matches = 0;
                        next += 1;
                    }
                    skipped += 1;
                    if next == targets.len() || skipped > budget {
                        gave_up = next < targets.len();
                        return Ok(trixdb_storage::Visit::Stop);
                    }
                    Ok(trixdb_storage::Visit::Continue)
                })?;
            if let Some(error) = failed {
                return Err(error);
            }
            if !gave_up && next < targets.len() {
                // The range ended: the current target is complete and every
                // later one has no entries.
                total = add_matches(total, targets[next].2, matches)?;
                next = targets.len();
            }
        }
        // Seek the rest. A partially swept key is recounted from its start.
        for i in next..targets.len() {
            let wanted = target(i, &targets);
            let end = key_codec::prefix_successor(wanted).unwrap_or_else(table_end);
            let mut count = 0u64;
            if let Some(instr) = &self.instr {
                instr.stats.count(&instr.stats.scan_visit_calls, 1);
            }
            self.read.scan_visit(partition, wanted, &end, &mut |_, _| {
                visit(&mut visited)?;
                count += 1;
                Ok(trixdb_storage::Visit::Continue)
            })?;
            total = add_matches(total, targets[i].2, count)?;
        }
        if let Some(instr) = &self.instr {
            instr.examined(visited);
        }
        Ok(total)
    }
}

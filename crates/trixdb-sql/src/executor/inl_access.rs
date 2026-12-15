//! Indexed nested-loop probe construction. The join loop lives in
//! `trixdb_executor::IndexedNestedLoopExec`; this type is the access path it
//! calls for every distinct outer key.

use std::sync::Arc;

use trixdb_core::{DbError, PartitionMeta, Row, Value};
use trixdb_ir::BinaryOp;
use trixdb_storage::FrozenReadView;

use crate::catalog::{IndexDef, TableDef};
use crate::controls::PlanInstrumentation;
use crate::expr::BoundExpr;
use trixdb_executor::volcano::add_matches;
use crate::rowstore::{LazyScan, UniqueProbe};

/// Cached access-shape analysis for the probe side of the indexed nested
/// loop (J2). The probe predicate is structurally identical for every key
/// group — equality conjuncts over fixed columns — so the access decision
/// is value-independent and only the encoded key bytes change. Binding the
/// template once per operator removes per-probe `BoundExpr` construction,
/// predicate analysis and access selection, which the join review measured
/// as the dominant cost of the ordinary loop. Re-encoding replicates the
/// exact bytes `decide_access` would produce; a probe whose value types
/// differ from the analyzed probe falls back to the full path because type
/// can change exactness.
enum ProbeTemplate {
    /// Full-primary-key point lookup: per-probe key encoding only.
    Point {
        /// Position in the probe value row of each primary-key column, in
        /// primary-key order.
        positions: Vec<usize>,
    },
    /// First-column equality on a secondary index: per-probe start/end
    /// re-encoding from the cached prefix.
    IndexEq {
        index: crate::catalog::IndexDef,
        prefix: Vec<u8>,
        first_desc: bool,
        value_position: usize,
        index_columns: Vec<(trixdb_core::DataType, bool)>,
        /// Covering decode plan shared across every probe of this operator
        /// (J1/J2) — coverage is invariant per access shape, so the
        /// analysis runs once at template creation.
        covering: Option<std::sync::Arc<crate::rowstore::CoveringLayout>>,
    },
    /// Shape the template does not cover: full per-probe analysis forever.
    /// Correct, just not cheaper.
    Generic,
}

pub struct SqlInlAccess {
    read: Arc<FrozenReadView>,
    table: Arc<TableDef>,
    partitions: Vec<PartitionMeta>,
    right_keys: Vec<usize>,
    needed_columns: Option<Vec<bool>>,
    instr: Option<Arc<PlanInstrumentation>>,
    output_reachable: Option<Vec<bool>>,
    probe_template: Option<(ProbeTemplate, Vec<std::mem::Discriminant<Value>>)>,
    spare_scan: Option<LazyScan>,
    count_keys: Vec<u8>,
}

struct ScanProbe {
    scan: LazyScan,
}

impl trixdb_executor::volcano::RowProbe for ScanProbe {
    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        Ok(LazyScan::next_row(&mut self.scan)?.map(|located| Row::new(located.values)))
    }

    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any + Send> {
        self
    }
}

impl SqlInlAccess {
    pub(crate) fn new(
        read: Arc<FrozenReadView>,
        table: Arc<TableDef>,
        partitions: Vec<PartitionMeta>,
        right_keys: Vec<usize>,
        needed_columns: Option<Vec<bool>>,
        instr: Option<Arc<PlanInstrumentation>>,
        output_reachable: Option<Vec<bool>>,
    ) -> Self {
        Self {
            read,
            table,
            partitions,
            right_keys,
            needed_columns,
            instr,
            output_reachable,
            probe_template: None,
            spare_scan: None,
            count_keys: Vec::new(),
        }
    }

    fn build_probe(&mut self, key_values: &[Value]) -> Result<crate::rowstore::LazyScan, DbError> {
        if let Some((template, tags)) = &self.probe_template {
            let types_match = tags.len() == key_values.len()
                && tags
                    .iter()
                    .zip(key_values)
                    .all(|(tag, value)| *tag == std::mem::discriminant(value));
            if types_match {
                match template {
                    ProbeTemplate::Point { positions } => {
                        // Exactness parity: the access machinery encodes the
                        // type-directed conversion of the probe, never the
                        // raw value — an Int64 probing a NUMBER column encodes
                        // in decimal form. Conversion failure is value-
                        // dependent, so it falls back to full analysis.
                        let mut ordered = Vec::with_capacity(positions.len());
                        for (pk_column, position) in
                            self.table.primary_key.iter().zip(positions.iter())
                        {
                            let raw = &key_values[*position];
                            let column = &self.table.columns[*pk_column];
                            let Some(converted) =
                                crate::rowstore::convert_column_probe(raw, column)
                            else {
                                return Ok(self.build_probe_analyzed(key_values, false));
                            };
                            ordered.push(converted);
                        }
                        let key = trixdb_storage::key_codec::row_key(self.table.id, &ordered);
                        return Ok(crate::rowstore::LazyScan::with_access_decision_covering(
                            std::sync::Arc::clone(&self.read),
                            std::sync::Arc::clone(&self.table),
                            self.partitions.clone(),
                            crate::rowstore::AccessDecision::Point { key },
                            self.needed_columns.clone(),
                            self.instr.clone(),
                            self.output_reachable.clone(),
                        ));
                    }
                    ProbeTemplate::IndexEq {
                        index,
                        prefix,
                        first_desc,
                        value_position,
                        index_columns,
                        covering,
                    } => {
                        // Exact parity with index_scan_range for an inclusive
                        // first-column equality: start is the prefix plus the
                        // encoded component, end is its prefix successor. The
                        // component is the type-directed conversion of the
                        // probe — never the raw value — exactly like the
                        // analyzed path.
                        let column_idx = index.columns.first().expect("indexed column").column_idx;
                        let column = &self.table.columns[column_idx];
                        let raw = &key_values[*value_position];
                        let Some(converted) = crate::rowstore::convert_column_probe(raw, column)
                        else {
                            return Ok(self.build_probe_analyzed(key_values, false));
                        };
                        let mut start = prefix.clone();
                        start.extend_from_slice(&trixdb_storage::key_codec::encode_key_component(
                            &converted,
                            *first_desc,
                        ));
                        let end = trixdb_storage::key_codec::prefix_successor(&start)
                            .unwrap_or_else(|| {
                                trixdb_storage::key_codec::row_prefix_end(self.table.id)
                            });
                        if let Some(mut scan) = self.spare_scan.take() {
                            // Probe reuse: the exhausted scan resets to the
                            // new equality range in place — no construction,
                            // no allocation, no coverage re-analysis.
                            scan.reset_index_range(start, end)?;
                            return Ok(scan);
                        }
                        return Ok(crate::rowstore::LazyScan::with_covering_layout(
                            std::sync::Arc::clone(&self.read),
                            std::sync::Arc::clone(&self.table),
                            self.partitions.clone(),
                            crate::rowstore::AccessDecision::IndexRange {
                                index: index.clone(),
                                start,
                                end,
                                index_columns: index_columns.clone(),
                            },
                            self.needed_columns.clone(),
                            self.instr.clone(),
                            self.output_reachable.clone(),
                            covering.clone(),
                        ));
                    }
                    ProbeTemplate::Generic => {}
                }
            }
            // Type drift or an unshaped access: full analysis without
            // re-caching — correctness always beats template hits.
            return Ok(self.build_probe_analyzed(key_values, false));
        }
        Ok(self.build_probe_analyzed(key_values, true))
    }

    fn build_probe_analyzed(
        &mut self,
        key_values: &[Value],
        cache: bool,
    ) -> crate::rowstore::LazyScan {
        let mut predicate: Option<BoundExpr> = None;
        for (right_key, value) in self.right_keys.iter().zip(key_values) {
            let equality = BoundExpr::Binary {
                left: Box::new(BoundExpr::Column {
                    index: *right_key,
                    data_type: self.table.columns[*right_key].data_type.clone(),
                    declared: self.table.columns[*right_key].declared.clone(),
                }),
                op: trixdb_ir::BinaryOp::Eq,
                right: Box::new(BoundExpr::Literal(value.clone())),
            };
            predicate = match predicate {
                None => Some(equality),
                Some(existing) => Some(BoundExpr::Binary {
                    left: Box::new(existing),
                    op: trixdb_ir::BinaryOp::And,
                    right: Box::new(equality),
                }),
            };
        }
        let force_base = self
            .instr
            .as_deref()
            .is_some_and(|instr| instr.controls.force_base_scan);
        let access = crate::rowstore::decide_access(&self.table, predicate.as_ref(), force_base);
        if cache {
            let tags: Vec<std::mem::Discriminant<Value>> =
                key_values.iter().map(std::mem::discriminant).collect();
            let template = match &access {
                crate::rowstore::AccessDecision::Point { .. } => {
                    // Every primary-key column must be constrained — the
                    // point decision proves it — so each pk column has a
                    // probe position.
                    let positions: Option<Vec<usize>> = self
                        .table
                        .primary_key
                        .iter()
                        .map(|column| self.right_keys.iter().position(|key| key == column))
                        .collect();
                    positions.map_or(ProbeTemplate::Generic, |positions| ProbeTemplate::Point {
                        positions,
                    })
                }
                crate::rowstore::AccessDecision::IndexRange {
                    index,
                    index_columns,
                    ..
                } => {
                    let first_column = index.columns.first().map(|column| column.column_idx);
                    let value_position = first_column
                        .and_then(|column| self.right_keys.iter().position(|key| *key == column));
                    match (first_column, value_position) {
                        (Some(_), Some(value_position)) => ProbeTemplate::IndexEq {
                            index: index.clone(),
                            prefix: trixdb_storage::key_codec::index_prefix(
                                self.table.id,
                                index.id,
                            ),
                            first_desc: index.columns.first().is_some_and(|column| column.desc),
                            value_position,
                            index_columns: index_columns.clone(),
                            covering: crate::rowstore::analyze_covering(
                                &self.table,
                                index,
                                index_columns,
                                self.needed_columns.as_deref(),
                                self.output_reachable.as_deref(),
                            )
                            .map(std::sync::Arc::new),
                        },
                        _ => ProbeTemplate::Generic,
                    }
                }
                crate::rowstore::AccessDecision::RowRange { .. } => ProbeTemplate::Generic,
            };
            self.probe_template = Some((template, tags));
        }
        crate::rowstore::LazyScan::with_access_decision_covering(
            std::sync::Arc::clone(&self.read),
            std::sync::Arc::clone(&self.table),
            self.partitions.clone(),
            access,
            self.needed_columns.clone(),
            self.instr.clone(),
            self.output_reachable.clone(),
        )
    }

}

impl trixdb_executor::volcano::InlAccess for SqlInlAccess {
    fn open(&mut self, key_values: &[Value]) -> Result<Box<dyn trixdb_executor::volcano::RowProbe>, DbError> {
        let scan = self.build_probe(key_values)?;
        Ok(Box::new(ScanProbe { scan }))
    }

    fn recycle(&mut self, probe: Box<dyn trixdb_executor::volcano::RowProbe>) {
        let any = probe.into_any();
        if let Ok(probe) = any.downcast::<ScanProbe>() {
            self.spare_scan = Some(probe.scan);
        }
    }

    fn count_index_groups(
        &mut self,
        groups: &mut std::collections::VecDeque<(Vec<Value>, Vec<Value>, Vec<usize>)>,
        cancel: &trixdb_core::cancel::Cancel,
    ) -> Result<u64, DbError> {
        if self.right_keys.len() != 1
            || groups.is_empty()
            // A leading primary-key join probes rows, not index entries.
            || self.table.primary_key.first() == Some(&self.right_keys[0])
        {
            return Ok(0);
        }
        if self.probe_template.is_none() {
            // Analyze the access shape once; the scan itself is not needed.
            let first = groups[0].0.clone();
            self.build_probe(&first)?;
        }
        let Some((
            ProbeTemplate::IndexEq {
                index,
                prefix,
                first_desc,
                value_position,
                ..
            },
            tags,
        )) = &self.probe_template
        else {
            return Ok(0);
        };
        let column = &self.table.columns[self.right_keys[0]];
        let column_type = &column.data_type;
        if matches!(column_type, DataType::Float64)
            || index.columns.first().map(|column| column.column_idx) != Some(self.right_keys[0])
            || self.partitions.len() != 1
        {
            return Ok(0);
        }
        // Encoded targets live in one buffer: (start, end, multiplicity).
        self.count_keys.clear();
        let mut targets: Vec<(usize, usize, usize)> = Vec::with_capacity(groups.len());
        let arena = &mut self.count_keys;
        groups.retain(|(key_values, _, positions)| {
            let raw = &key_values[*value_position];
            if tags.first() != Some(&std::mem::discriminant(raw)) {
                return true;
            }
            let Some(converted) = crate::rowstore::convert_column_probe(raw, column) else {
                return true;
            };
            let start = arena.len();
            arena.extend_from_slice(prefix);
            arena.extend_from_slice(&trixdb_storage::key_codec::encode_key_component(
                &converted,
                *first_desc,
            ));
            targets.push((start, arena.len(), positions.len()));
            false
        });
        if targets.is_empty() {
            return Ok(0);
        }
        let arena = &self.count_keys;
        targets.sort_unstable_by(|a, b| arena[a.0..a.1].cmp(&arena[b.0..b.1]));
        let target = |i: usize, targets: &[(usize, usize, usize)]| {
            &arena[targets[i].0..targets[i].1]
        };
        let partition = self.partitions[0].id;
        let table_end = || trixdb_storage::key_codec::row_prefix_end(self.table.id);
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
            let end = trixdb_storage::key_codec::prefix_successor(last).unwrap_or_else(table_end);
            if let Some(instr) = &self.instr {
                instr.stats.count(&instr.stats.scan_visit_calls, 1);
            }
            let mut failed = None;
            self.read.scan_visit(
                partition,
                target(0, &targets),
                &end,
                &mut |key, _| {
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
                        if let Err(error) = add_matches(total, targets[next].2, matches)
                            .map(|sum| total = sum)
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
                },
            )?;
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
            let end = trixdb_storage::key_codec::prefix_successor(wanted).unwrap_or_else(table_end);
            let mut count = 0u64;
            if let Some(instr) = &self.instr {
                instr.stats.count(&instr.stats.scan_visit_calls, 1);
            }
            self.read
                .scan_visit(partition, wanted, &end, &mut |_, _| {
                    visit(&mut visited)?;
                    count += 1;
                    Ok(trixdb_storage::Visit::Continue)
                })?;
            total = add_matches(total, targets[i].2, count)?;
        }
        Ok(total)
    }

}

impl trixdb_executor::volcano::UniqueLookup for UniqueProbe {
    fn encode_key(&self, values: &[&Value], out: &mut Vec<u8>) -> bool {
        UniqueProbe::encode(self, values, out)
    }

    fn fetch_row(&mut self, key: &[u8], out: &mut Vec<Value>) -> Result<bool, DbError> {
        UniqueProbe::fetch(self, key, out)
    }
}

//! When hashing the inner side of a join beats probing it once per outer row.

use std::sync::Arc;

use trixdb_catalog::TableDef;
use trixdb_core::cancel::Cancel;
use trixdb_core::{DbError, PartitionMeta};
use trixdb_ir::access::AccessPath;
use trixdb_ir::controls::PlanInstrumentation;
use trixdb_ir::expr::BoundExpr;
use trixdb_ir::spec::JoinType;
use trixdb_storage::{FrozenReadView, Visit, key_codec};

use crate::LazyScan;
use crate::operators::{Executor, HashJoinExec, OperatorLimits, ScanExec};
use crate::physical::{PhysicalPlan, PhysicalScanSpec};
use crate::volcano::{HashAlternative, PROBED_BEFORE_ASKING, ProbedJoin};

/// Relative costs, calibrated on the join probe (`examples/join_lab.rs`): one
/// index probe per outer row, one row reached through it, one inner row read
/// into a hash table, and one lookup in that table.
const PROBE: u128 = 10;
const MATCH: u128 = 6;
const BUILD: u128 = 7;
const LOOKUP: u128 = 1;

/// Whether hashing `inner` rows is expected to beat `outer` probes of `fanout`
/// partitions each, finding `matches` rows, by at least a fifth.
pub fn hash_is_cheaper(outer: u64, inner: u64, matches: u128, fanout: usize) -> bool {
    let probe = u128::from(outer) * PROBE * fanout as u128 + matches * MATCH;
    let hash = u128::from(inner) * BUILD + u128::from(outer) * LOOKUP;
    probe * 5 > hash * 6
}

/// What a join that probes its inner table can turn into. The number of outer
/// rows is rarely known when a statement starts, so the join asks along the
/// way: once probing has cost what reading the inner table would have, the
/// rest of the outer rows are joined by hash. That never costs more than about
/// twice the better choice.
pub(crate) struct HashSwitch {
    pub(crate) frozen: Arc<FrozenReadView>,
    pub(crate) table: Arc<TableDef>,
    pub(crate) partitions: Vec<PartitionMeta>,
    /// Probes one outer row makes.
    pub(crate) fanout: usize,
    pub(crate) needed_columns: Option<Vec<bool>>,
    /// Predicate over the inner table alone.
    pub(crate) inner_filter: Option<BoundExpr>,
    /// The table whose every row drives the join, when one does.
    pub(crate) outer: Option<(u32, Vec<PartitionMeta>)>,
    pub(crate) limits: OperatorLimits,
    pub(crate) instr: Option<Arc<PlanInstrumentation>>,
    pub(crate) cancel: Cancel,
}

/// The table `plan` reads whole, if it does nothing else.
pub(crate) fn whole_table(plan: &PhysicalPlan) -> Option<(u32, Vec<PartitionMeta>)> {
    match plan {
        PhysicalPlan::Scan(PhysicalScanSpec {
            table,
            partitions,
            path: AccessPath::Full,
            filter: None,
            ..
        }) => Some((table.id, partitions.clone())),
        _ => None,
    }
}

/// Inner rows read to learn how wide they are.
const WIDTH_SAMPLE: u64 = 16;

impl HashSwitch {
    fn rows(&self, table: u32, partitions: &[PartitionMeta]) -> Result<Option<u64>, DbError> {
        let (start, end) = key_codec::row_range(table);
        let mut rows = 0u64;
        for partition in partitions {
            let Some(some) = self.frozen.estimate_range(partition.id, &start, &end)? else {
                return Ok(None);
            };
            rows = rows.saturating_add(some);
        }
        Ok(Some(rows))
    }

    /// The inner rows, when a hash table of them is sure to fit the budget:
    /// probing never runs out of memory, so its replacement must not either.
    fn hashable_rows(&self) -> Result<Option<u64>, DbError> {
        let Some(rows) = self.rows(self.table.id, &self.partitions)? else {
            return Ok(None);
        };
        let (start, end) = key_codec::row_range(self.table.id);
        let (mut sampled, mut bytes) = (0u64, 0u64);
        if let Some(partition) = self.partitions.first() {
            self.frozen
                .scan_visit(partition.id, &start, &end, &mut |_, value| {
                    sampled += 1;
                    bytes += value.len() as u64;
                    Ok(if sampled < WIDTH_SAMPLE {
                        Visit::Continue
                    } else {
                        Visit::Stop
                    })
                })?;
        }
        let width = 64 * (self.table.columns.len() as u64 + 1) + 4 * bytes / sampled.max(1);
        Ok((rows.saturating_mul(width) <= self.limits.budget_bytes / 4).then_some(rows))
    }
}

impl HashAlternative<BoundExpr> for HashSwitch {
    fn pays_for_whole_table(&self) -> Result<bool, DbError> {
        let Some((table, partitions)) = &self.outer else {
            return Ok(false);
        };
        let Some(outer) = self.rows(*table, partitions)? else {
            return Ok(false);
        };
        if outer <= PROBED_BEFORE_ASKING {
            return Ok(false);
        }
        Ok(self
            .hashable_rows()?
            .is_some_and(|inner| hash_is_cheaper(outer, inner, 0, self.fanout)))
    }

    fn probes_worth(&self) -> Result<Option<u64>, DbError> {
        if self.pays_for_whole_table()? {
            return Ok(Some(0));
        }
        Ok(self.hashable_rows()?.map(|inner| {
            u64::try_from(u128::from(inner) * BUILD / (PROBE * self.fanout.max(1) as u128))
                .unwrap_or(u64::MAX)
        }))
    }

    fn hash(
        self: Box<Self>,
        left: Box<dyn Executor>,
        join: ProbedJoin<BoundExpr>,
    ) -> Result<Box<dyn Executor>, DbError> {
        if let Some(instr) = &self.instr {
            instr.stats.count(&instr.stats.adaptive_hash_joins, 1);
        }
        let needed_columns = self.needed_columns.map(|mut needed| {
            for key in &join.right_keys {
                needed[*key] = true;
            }
            needed
        });
        let mut scan = LazyScan::new(
            self.frozen,
            self.table,
            self.partitions,
            &AccessPath::Full,
            false,
            needed_columns,
            None,
            self.instr,
        )?;
        if let Some(filter) = self.inner_filter {
            scan.push_filter(filter, self.cancel.clone());
        }
        let right = Box::new(ScanExec::new(
            scan,
            std::sync::Arc::<[_]>::from(join.right_schema),
            self.cancel,
        ));
        Ok(Box::new(
            HashJoinExec::new(
                left,
                right,
                if join.keep_unmatched {
                    JoinType::Left
                } else {
                    JoinType::Inner
                },
                join.left_keys,
                join.right_keys,
                join.residual,
            )
            .with_limits(self.limits),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::hash_is_cheaper;

    #[test]
    fn hash_wins_only_when_the_outer_side_is_large_for_the_inner() {
        assert!(!hash_is_cheaper(50, 500, 5, 1));
        assert!(!hash_is_cheaper(50, 50_000, 500, 1));
        assert!(hash_is_cheaper(5_000, 500, 500, 1));
        assert!(hash_is_cheaper(5_000, 5_000, 5_000, 1));
        assert!(!hash_is_cheaper(5_000, 50_000, 50_000, 1));
        assert!(hash_is_cheaper(5_000, 50_000, 50_000, 10));
    }
}

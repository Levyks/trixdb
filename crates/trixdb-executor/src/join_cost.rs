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

/// Relative costs of what a join does, about 15 ns each on the machine they
/// were measured on. A row a scan reads:
pub const SCAN: u64 = 3;
/// A row put in a hash table, and one looked up in it.
pub const BUILD: u64 = 14;
pub const LOOKUP: u64 = 4;

/// How an indexed join finds the inner rows of one outer row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    /// One row by a unique key.
    Unique,
    /// Neighbours in the primary key.
    PrimaryRange,
    /// Entries of an index, each leading to a row elsewhere.
    Index,
}

/// A probe that finds its rows read ahead, and each row passed over on the
/// way to them.
pub const FOLLOW: u64 = 12;
pub const PASS: u64 = 1;

impl Probe {
    /// The probe that equality with `column` of `table` makes.
    pub fn of(table: &TableDef, column: usize) -> Self {
        if table.primary_key.first() == Some(&column) {
            Self::PrimaryRange
        } else {
            Self::Index
        }
    }

    /// Cost of a probe, whatever it finds.
    pub const fn cost(self) -> u64 {
        match self {
            Self::Unique => 23,
            Self::PrimaryRange | Self::Index => 55,
        }
    }

    /// Cost of each row found.
    pub const fn per_match(self) -> u64 {
        match self {
            Self::Unique => 0,
            Self::PrimaryRange => 5,
            Self::Index => 35,
        }
    }
}

/// Whether hashing `inner` rows is expected to beat `outer` probes of `fanout`
/// partitions each, finding `matches` rows, by at least a fifth.
pub fn hash_is_cheaper(probe: Probe, outer: u64, inner: u64, matches: u128, fanout: usize) -> bool {
    let probed = u128::from(outer) * u128::from(probe.cost()) * fanout as u128
        + matches * u128::from(probe.per_match());
    let hashed =
        u128::from(inner) * u128::from(SCAN + BUILD) + u128::from(outer) * u128::from(LOOKUP);
    probed * 5 > hashed * 6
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
    pub(crate) probe: Probe,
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
            narrowed: None,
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
        // A whole table joined along a key finds about every inner row once.
        Ok(self.hashable_rows()?.is_some_and(|inner| {
            hash_is_cheaper(self.probe, outer, inner, u128::from(inner), self.fanout)
        }))
    }

    fn probes_worth(&self) -> Result<Option<u64>, DbError> {
        if self.pays_for_whole_table()? {
            return Ok(Some(0));
        }
        Ok(self.hashable_rows()?.map(|inner| {
            let probe = self.probe.cost() * self.fanout.max(1) as u64 + self.probe.per_match();
            inner.saturating_mul(SCAN + BUILD) / probe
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
    use super::{Probe, hash_is_cheaper};

    #[test]
    fn hash_wins_only_when_the_outer_side_is_large_for_the_inner() {
        assert!(!hash_is_cheaper(Probe::Index, 50, 500, 5, 1));
        assert!(!hash_is_cheaper(Probe::Index, 50, 50_000, 500, 1));
        assert!(hash_is_cheaper(Probe::Index, 5_000, 500, 500, 1));
        assert!(hash_is_cheaper(Probe::Index, 5_000, 5_000, 5_000, 1));
        assert!(!hash_is_cheaper(
            Probe::PrimaryRange,
            5_000,
            50_000,
            50_000,
            1
        ));
        assert!(hash_is_cheaper(
            Probe::PrimaryRange,
            5_000,
            50_000,
            50_000,
            10
        ));
        assert!(!hash_is_cheaper(Probe::Unique, 5_000, 50_000, 5_000, 1));
        assert!(hash_is_cheaper(Probe::Unique, 50_000, 10_000, 50_000, 1));
    }
}

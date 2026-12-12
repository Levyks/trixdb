/// Partition identifier. Partition zero is the catalog/default unpartitioned store.
pub type PartitionId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum IntervalUnit {
    Hour,
    Day,
    Month,
    Year,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PartitionSpec {
    pub column_idx: usize,
    pub interval_unit: IntervalUnit,
    pub interval_count: u32,
    pub retention: Option<(IntervalUnit, u32)>,
    /// Exclusive upper bound of the last explicit range partition. When
    /// present, automatic interval buckets are anchored to this Oracle
    /// transition point instead of the epoch/calendar grid.
    #[serde(default)]
    pub transition_bound: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PartitionMeta {
    pub id: PartitionId,
    pub name: String,
    /// Inclusive lower timestamp bound, UTC microseconds.
    pub low_bound: i64,
    /// Exclusive upper timestamp bound, UTC microseconds.
    pub high_bound: i64,
}

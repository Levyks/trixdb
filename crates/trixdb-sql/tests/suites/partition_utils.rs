#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::{IntervalUnit, PartitionMeta};
use trixdb_ir::CompareOp;
use trixdb_rowstore::partition_runtime::{
    MICROS_PER_DAY, MICROS_PER_HOUR, TimestampComparison, add_interval, anchored_bucket_bounds,
    bounds_from_comparisons, bucket_bounds, expired_partitions, partition_name, prune_partitions,
    retention_cutoff, subtract_interval,
};

fn micros(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
    chrono::NaiveDate::from_ymd_opt(year, month, day)
        .unwrap()
        .and_hms_micro_opt(hour, minute, second, 0)
        .unwrap()
        .and_utc()
        .timestamp_micros()
}

fn midnight(year: i32, month: u32, day: u32) -> i64 {
    micros(year, month, day, 0, 0, 0)
}

fn part(id: u64, low_bound: i64, high_bound: i64) -> PartitionMeta {
    PartitionMeta {
        id,
        name: format!("P{id}"),
        low_bound,
        high_bound,
    }
}

fn part_ids(parts: &[PartitionMeta]) -> Vec<u64> {
    parts.iter().map(|part| part.id).collect()
}

#[test]
fn month_buckets_and_intervals_handle_leap_years() {
    let leap_day = micros(2024, 2, 29, 15, 30, 0);
    assert_eq!(
        bucket_bounds(leap_day, IntervalUnit::Month, 1).unwrap(),
        (midnight(2024, 2, 1), midnight(2024, 3, 1))
    );

    assert_eq!(
        add_interval(micros(2024, 1, 31, 10, 0, 0), IntervalUnit::Month, 1).unwrap(),
        micros(2024, 2, 29, 10, 0, 0)
    );
    assert_eq!(
        subtract_interval(micros(2024, 3, 31, 10, 0, 0), IntervalUnit::Month, 1).unwrap(),
        micros(2024, 2, 29, 10, 0, 0)
    );
    assert_eq!(
        add_interval(micros(2023, 1, 31, 10, 0, 0), IntervalUnit::Month, 1).unwrap(),
        micros(2023, 2, 28, 10, 0, 0)
    );
    assert_eq!(
        add_interval(micros(2024, 2, 29, 10, 0, 0), IntervalUnit::Year, 1).unwrap(),
        micros(2025, 2, 28, 10, 0, 0)
    );
}

#[test]
fn negative_timestamps_use_floor_bucket_alignment() {
    assert_eq!(
        bucket_bounds(-1, IntervalUnit::Hour, 1).unwrap(),
        (-MICROS_PER_HOUR, 0)
    );
    assert_eq!(
        bucket_bounds(-MICROS_PER_HOUR, IntervalUnit::Hour, 1).unwrap(),
        (-MICROS_PER_HOUR, 0)
    );
    assert_eq!(
        bucket_bounds(-MICROS_PER_HOUR - 1, IntervalUnit::Hour, 1).unwrap(),
        (-2 * MICROS_PER_HOUR, -MICROS_PER_HOUR)
    );
    assert_eq!(
        bucket_bounds(-1, IntervalUnit::Day, 1).unwrap(),
        (-MICROS_PER_DAY, 0)
    );

    let december_1969 = micros(1969, 12, 15, 12, 0, 0);
    assert_eq!(
        bucket_bounds(december_1969, IntervalUnit::Month, 3).unwrap(),
        (midnight(1969, 10, 1), midnight(1970, 1, 1))
    );
}

#[test]
fn counts_greater_than_one_define_wider_buckets() {
    let afternoon = micros(2026, 12, 11, 13, 20, 0);
    assert_eq!(
        bucket_bounds(afternoon, IntervalUnit::Hour, 6).unwrap(),
        (
            micros(2026, 12, 11, 12, 0, 0),
            micros(2026, 12, 11, 18, 0, 0)
        )
    );

    assert_eq!(
        bucket_bounds(1, IntervalUnit::Day, 2).unwrap(),
        (0, 2 * MICROS_PER_DAY)
    );
    assert_eq!(
        bucket_bounds(-1, IntervalUnit::Day, 2).unwrap(),
        (-2 * MICROS_PER_DAY, 0)
    );

    let may = micros(2024, 5, 15, 8, 0, 0);
    assert_eq!(
        bucket_bounds(may, IntervalUnit::Month, 3).unwrap(),
        (midnight(2024, 4, 1), midnight(2024, 7, 1))
    );
}

#[test]
fn anchored_buckets_follow_the_transition_point() {
    let anchor = micros(2020, 2, 15, 6, 30, 0);
    assert_eq!(
        anchored_bucket_bounds(
            micros(2020, 3, 14, 6, 29, 0),
            IntervalUnit::Month,
            1,
            Some(anchor),
        )
        .unwrap(),
        (micros(2020, 2, 15, 6, 30, 0), micros(2020, 3, 15, 6, 30, 0))
    );
    assert_eq!(
        anchored_bucket_bounds(
            micros(2020, 3, 15, 6, 30, 0),
            IntervalUnit::Month,
            1,
            Some(anchor),
        )
        .unwrap(),
        (micros(2020, 3, 15, 6, 30, 0), micros(2020, 4, 15, 6, 30, 0))
    );
    assert_eq!(
        anchored_bucket_bounds(
            micros(2020, 5, 14, 0, 0, 0),
            IntervalUnit::Month,
            3,
            Some(anchor),
        )
        .unwrap(),
        (micros(2020, 2, 15, 6, 30, 0), micros(2020, 5, 15, 6, 30, 0))
    );

    let fixed_anchor = micros(2024, 1, 1, 5, 30, 0);
    assert_eq!(
        anchored_bucket_bounds(
            micros(2024, 1, 1, 11, 29, 0),
            IntervalUnit::Hour,
            6,
            Some(fixed_anchor),
        )
        .unwrap(),
        (micros(2024, 1, 1, 5, 30, 0), micros(2024, 1, 1, 11, 30, 0))
    );
    assert_eq!(
        anchored_bucket_bounds(
            micros(2024, 1, 1, 11, 30, 0),
            IntervalUnit::Hour,
            6,
            Some(fixed_anchor),
        )
        .unwrap(),
        (micros(2024, 1, 1, 11, 30, 0), micros(2024, 1, 1, 17, 30, 0))
    );
}

#[test]
fn anchored_month_buckets_use_end_of_month_clamping() {
    let anchor = micros(2024, 1, 31, 10, 0, 0);
    assert_eq!(
        anchored_bucket_bounds(
            micros(2024, 3, 30, 10, 0, 0),
            IntervalUnit::Month,
            1,
            Some(anchor),
        )
        .unwrap(),
        (micros(2024, 2, 29, 10, 0, 0), micros(2024, 3, 31, 10, 0, 0))
    );
    assert_eq!(
        anchored_bucket_bounds(
            micros(2024, 3, 31, 10, 0, 0),
            IntervalUnit::Month,
            1,
            Some(anchor),
        )
        .unwrap(),
        (micros(2024, 3, 31, 10, 0, 0), micros(2024, 4, 30, 10, 0, 0))
    );
}

#[test]
fn zero_counts_are_rejected() {
    for unit in [
        IntervalUnit::Hour,
        IntervalUnit::Day,
        IntervalUnit::Month,
        IntervalUnit::Year,
    ] {
        assert!(bucket_bounds(0, unit, 0).is_err());
        assert!(add_interval(0, unit, 0).is_err());
        assert!(subtract_interval(0, unit, 0).is_err());
        assert!(retention_cutoff(0, unit, 0).is_err());
    }
}

#[test]
fn partition_names_are_stable_calendar_names() {
    let low = micros(2026, 12, 11, 13, 0, 0);
    assert_eq!(partition_name(low, IntervalUnit::Year), "P_2026");
    assert_eq!(partition_name(low, IntervalUnit::Month), "P_2026_12");
    assert_eq!(partition_name(low, IntervalUnit::Day), "P_2026_12_11");
    assert_eq!(partition_name(low, IntervalUnit::Hour), "P_2026_12_11_13");
    assert_eq!(partition_name(-1, IntervalUnit::Hour), "P_1969_12_31_23");
}

fn january_parts() -> Vec<PartitionMeta> {
    (1_u32..=4)
        .map(|day| {
            let day = u64::from(day);
            part(
                day,
                midnight(2026, 1, day as u32),
                midnight(2026, 1, day as u32 + 1),
            )
        })
        .collect()
}

#[test]
fn pruning_equality_uses_inclusive_lower_exclusive_upper_bounds() {
    let noon = micros(2026, 1, 2, 12, 0, 0);
    let bounds = bounds_from_comparisons(&[TimestampComparison::new(CompareOp::Eq, noon)]);
    assert_eq!(bounds.min_incl, Some(noon));
    assert_eq!(bounds.max_excl, Some(noon + 1));
    assert_eq!(
        part_ids(&prune_partitions(&january_parts(), &bounds)),
        vec![2]
    );
}

#[test]
fn pruning_between_treats_both_endpoints_as_inclusive() {
    let low = micros(2026, 1, 2, 12, 0, 0);
    let high = micros(2026, 1, 3, 12, 0, 0);
    let bounds = bounds_from_comparisons(&[
        TimestampComparison::new(CompareOp::GtEq, low),
        TimestampComparison::new(CompareOp::LtEq, high),
    ]);
    assert_eq!(bounds.min_incl, Some(low));
    assert_eq!(bounds.max_excl, Some(high + 1));
    assert_eq!(
        part_ids(&prune_partitions(&january_parts(), &bounds)),
        vec![2, 3]
    );
}

#[test]
fn lower_level_comparisons_can_tighten_to_empty_bounds() {
    let bounds = bounds_from_comparisons(&[
        TimestampComparison::new(CompareOp::GtEq, midnight(2026, 1, 3)),
        TimestampComparison::new(CompareOp::Lt, midnight(2026, 1, 2)),
    ]);
    assert!(bounds.is_empty());
    assert!(prune_partitions(&january_parts(), &bounds).is_empty());
}

#[test]
fn retention_expiry_uses_cutoff_and_returns_oldest_first() {
    let cutoff = midnight(2026, 1, 10);
    let old2 = part(2, cutoff - 3 * MICROS_PER_DAY, cutoff - 2 * MICROS_PER_DAY);
    let exact = part(4, cutoff - MICROS_PER_DAY, cutoff);
    let old1 = part(1, cutoff - 2 * MICROS_PER_DAY, cutoff - MICROS_PER_DAY);
    let current = part(3, cutoff, cutoff + MICROS_PER_DAY);
    let parts = vec![current, exact.clone(), old1.clone(), old2.clone()];

    let expired = expired_partitions(&parts, cutoff);
    assert_eq!(part_ids(&expired), vec![2, 1, 4]);
    assert!(expired.iter().any(|part| part.id == exact.id));

    let now = micros(2026, 2, 10, 0, 0, 0);
    assert_eq!(
        retention_cutoff(now, IntervalUnit::Month, 1).unwrap(),
        midnight(2026, 1, 10)
    );
}

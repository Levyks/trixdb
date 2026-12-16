    use super::*;
    use crate::operators::{MergeJoinExec, VecExec};
    use crate::volcano::Executor;
    use trixdb_core::numeric::NumericDomain;
    use trixdb_core::{ColumnMeta, Row, Value};

    fn int_row(id: i64, payload: i64) -> Row {
        Row::new(vec![Value::Int64(id), Value::Int64(payload)])
    }

    fn null_key_row(payload: i64) -> Row {
        Row::new(vec![Value::Null, Value::Int64(payload)])
    }

    fn schema() -> Vec<ColumnMeta> {
        vec![
            ColumnMeta::new("k".to_string(), trixdb_core::DataType::Int64, true),
            ColumnMeta::new("v".to_string(), trixdb_core::DataType::Int64, true),
        ]
    }

    fn merge_exec(
        left_rows: Vec<Row>,
        right_rows: Vec<Row>,
    ) -> MergeJoinExec {
        let left: Box<dyn Executor> = Box::new(VecExec::new(schema(), left_rows));
        let right: Box<dyn Executor> = Box::new(VecExec::new(schema(), right_rows));
        MergeJoinExec::new(left, right, 0, 0, NumericDomain::Int, None, schema())
    }

    fn collect(mut exec: MergeJoinExec) -> Vec<(i64, i64)> {
        let mut out = Vec::new();
        while let Some(row) = exec.next_row().unwrap() {
            // combined: left k, left v, right k, right v — keys at 0 and 2.
            let left_key = match &row.values[0] {
                Value::Int64(v) => *v,
                other => panic!("left key {other:?}"),
            };
            let right_key = match &row.values[2] {
                Value::Int64(v) => *v,
                other => panic!("right key {other:?}"),
            };
            out.push((left_key, right_key));
        }
        out
    }

    #[test]
    fn merge_matches_exactly_the_intersection() {
        let left = vec![int_row(1, 10), int_row(3, 30), int_row(5, 50), int_row(7, 70)];
        let right = vec![int_row(2, 20), int_row(3, 31), int_row(5, 51), int_row(9, 90)];
        let pairs = collect(merge_exec(left, right));
        assert_eq!(pairs, vec![(3, 3), (5, 5)]);
    }

    #[test]
    fn merge_streams_right_duplicates_against_unique_left() {
        let left = vec![int_row(1, 10), int_row(3, 30)];
        let right = vec![
            int_row(1, 100),
            int_row(1, 101),
            int_row(1, 102),
            int_row(3, 300),
        ];
        let pairs = collect(merge_exec(left, right));
        assert_eq!(pairs, vec![(1, 1), (1, 1), (1, 1), (3, 3)]);
    }

    #[test]
    fn merge_skips_null_keys_on_both_sides() {
        let left = vec![null_key_row(1), int_row(2, 20), int_row(4, 40)];
        let right = vec![null_key_row(9), int_row(2, 21), int_row(3, 30)];
        let pairs = collect(merge_exec(left, right));
        assert_eq!(pairs, vec![(2, 2)]);
    }

    #[test]
    fn merge_empty_inputs_emit_nothing() {
        assert!(collect(merge_exec(vec![], vec![int_row(1, 1)])).is_empty());
        assert!(collect(merge_exec(vec![int_row(1, 1)], vec![])).is_empty());
        assert!(collect(merge_exec(vec![], vec![])).is_empty());
    }

    #[test]
    fn merge_disjoint_ranges_no_cross_emit() {
        let left = vec![int_row(1, 10), int_row(2, 20)];
        let right = vec![int_row(5, 50), int_row(6, 60)];
        assert!(collect(merge_exec(left, right)).is_empty());
        let left = vec![int_row(5, 50), int_row(6, 60)];
        let right = vec![int_row(1, 10), int_row(2, 20)];
        assert!(collect(merge_exec(left, right)).is_empty());
    }

    #[test]
    fn merge_count_matches_row_production() {
        let build = || {
            let left = vec![int_row(1, 10), int_row(3, 30), int_row(5, 50)];
            let right = vec![
                int_row(1, 100),
                int_row(1, 101),
                int_row(2, 200),
                int_row(3, 300),
                int_row(5, 500),
                int_row(5, 501),
                int_row(5, 502),
                int_row(7, 700),
            ];
            (left, right)
        };
        let (left, right) = build();
        let row_count = collect(merge_exec(left, right)).len() as u64;
        let (left, right) = build();
        let mut exec = merge_exec(left, right);
        let counted = exec.count_output_exact().unwrap();
        assert_eq!(counted, Some(row_count));
        assert_eq!(row_count, 6);
    }

    #[test]
    fn merge_count_empty_is_zero() {
        let mut exec = merge_exec(vec![int_row(1, 1)], vec![]);
        assert_eq!(exec.count_output_exact().unwrap(), Some(0));
    }

    #[test]
    fn merge_left_keys_must_advance_monotonically() {
        // Large interleaved gap walk: the smaller side advances each step.
        let left: Vec<Row> = (0..100i64).step_by(2).map(|k| int_row(k, k)).collect();
        let right: Vec<Row> = (0..100i64).step_by(3).map(|k| int_row(k, k)).collect();
        let pairs = collect(merge_exec(left, right));
        let expected: Vec<(i64, i64)> = (0..100i64)
            .filter(|k| k % 2 == 0 && k % 3 == 0)
            .map(|k| (k, k))
            .collect();
        assert_eq!(pairs, expected);
    }


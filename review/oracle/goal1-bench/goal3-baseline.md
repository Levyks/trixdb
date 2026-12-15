# TrixDB vs SQLite 3.54.1 (full run)

Ratio = trixdb time / sqlite time; above 1.00x means TrixDB is slower.

| workload | rows/op | mem p50 | mem min | file p50 | file min |
|---|---:|---:|---:|---:|---:|
| point_pk_prepared | 1.0 | 4.88x | 5.21x | 1.57x | 1.72x |
| point_pk_text | 1.0 | 4.77x | 5.18x | 1.51x | 1.57x |
| point_pk_literal_text | 1.0 | 10.90x | 11.41x | 6.17x | 6.67x |
| secondary_unique_lookup | 1.0 | 4.62x | 4.74x | 1.98x | 2.07x |
| secondary_multi_lookup | 5.6 | 6.38x | 7.20x | 4.08x | 4.34x |
| topk_range_filter | 25.0 | 617.24x | 777.78x | 588.59x | 630.66x |
| wide_projected_scan | 525.2 | 9.40x | 10.76x | 10.63x | 12.52x |
| join_selective_topk | 50.0 | 166.18x | 271.69x | 212.20x | 266.05x |
| join_10k_x_2k | 4340.0 | 8.17x | 8.16x | 8.72x | 8.49x |
| report_leftjoin_groupby_having | 4.0 | 3.64x | 3.03x | 4.07x | 3.38x |
| exists_semijoin | 742.8 | n/a | n/a | n/a | n/a |
| window_row_number | 4913.0 | 1.23x | 1.24x | 1.27x | 1.39x |
| window_top3_per_group | 3966.0 | 1.26x | 1.26x | 1.37x | 1.40x |
| insert_single | 1.0 | 3.05x | 3.04x | 1.61x | 1.49x |
| insert_single_read_committed | 1.0 | 3.03x | 2.81x | 1.82x | 1.63x |
| insert_batch_1000 | 1.0 | 5.63x | 7.05x | 7.30x | 6.97x |
| update_nonindexed | 1.0 | 3.64x | 3.77x | 1.45x | 1.35x |
| update_indexed | 1.0 | 4.99x | 4.74x | 1.74x | 1.54x |
| delete_indexed_range | 1.0 | 7.63x | 8.31x | 2.77x | 2.70x |
| mixed_80_20_t1 | 1.0 | 3.05x | 4.76x | 1.62x | 1.36x |
| mixed_80_20_t4 | 1.0 | 1.67x | 1.99x | 0.61x | 0.64x |
| mixed_80_20_t8 | 1.0 | 1.32x | 1.31x | 0.29x | 0.49x |

Microseconds per operation.

| workload | engine | samples x ops | min | p50 | p95 | p99 |
|---|---|---:|---:|---:|---:|---:|
| point_pk_prepared | trixdb-memory | 100x200 | 3.70 | 3.99 | 5.52 | 6.38 |
| point_pk_prepared | trixdb-file | 100x200 | 4.44 | 4.77 | 6.12 | 8.02 |
| point_pk_prepared | sqlite-memory | 100x200 | 0.71 | 0.82 | 1.12 | 1.35 |
| point_pk_prepared | sqlite-file | 100x200 | 2.58 | 3.04 | 3.65 | 4.65 |
| point_pk_text | trixdb-memory | 100x200 | 3.69 | 3.92 | 5.27 | 6.08 |
| point_pk_text | trixdb-file | 100x200 | 4.50 | 4.75 | 5.92 | 7.26 |
| point_pk_text | sqlite-memory | 100x200 | 0.71 | 0.82 | 1.08 | 1.52 |
| point_pk_text | sqlite-file | 100x200 | 2.87 | 3.15 | 4.16 | 5.70 |
| point_pk_literal_text | trixdb-memory | 100x200 | 26.42 | 29.35 | 35.40 | 36.10 |
| point_pk_literal_text | trixdb-file | 100x200 | 27.33 | 30.45 | 35.47 | 39.51 |
| point_pk_literal_text | sqlite-memory | 100x200 | 2.31 | 2.69 | 3.31 | 3.69 |
| point_pk_literal_text | sqlite-file | 100x200 | 4.10 | 4.93 | 6.42 | 6.71 |
| secondary_unique_lookup | trixdb-memory | 100x200 | 4.74 | 5.28 | 6.23 | 6.48 |
| secondary_unique_lookup | trixdb-file | 100x200 | 6.02 | 6.63 | 8.72 | 11.19 |
| secondary_unique_lookup | sqlite-memory | 100x200 | 1.00 | 1.14 | 1.65 | 2.89 |
| secondary_unique_lookup | sqlite-file | 100x200 | 2.91 | 3.34 | 4.10 | 4.54 |
| secondary_multi_lookup | trixdb-memory | 100x100 | 20.74 | 23.99 | 48.43 | 57.78 |
| secondary_multi_lookup | trixdb-file | 100x100 | 21.77 | 25.00 | 50.10 | 62.38 |
| secondary_multi_lookup | sqlite-memory | 100x100 | 2.88 | 3.76 | 7.24 | 8.87 |
| secondary_multi_lookup | sqlite-file | 100x100 | 5.01 | 6.13 | 13.11 | 15.41 |
| topk_range_filter | trixdb-memory | 100x10 | 7637.79 | 9770.94 | 12778.13 | 16447.18 |
| topk_range_filter | trixdb-file | 100x10 | 7530.09 | 10182.56 | 12510.99 | 14081.05 |
| topk_range_filter | sqlite-memory | 100x10 | 9.82 | 15.83 | 34.75 | 52.78 |
| topk_range_filter | sqlite-file | 100x10 | 11.94 | 17.30 | 36.48 | 48.43 |
| wide_projected_scan | trixdb-memory | 100x1 | 3405.40 | 3917.10 | 6280.90 | 7401.10 |
| wide_projected_scan | trixdb-file | 100x1 | 3991.20 | 4538.20 | 7407.00 | 8434.50 |
| wide_projected_scan | sqlite-memory | 100x1 | 316.50 | 416.50 | 786.40 | 885.50 |
| wide_projected_scan | sqlite-file | 100x1 | 318.70 | 426.80 | 773.90 | 1091.10 |
| join_selective_topk | trixdb-memory | 100x1 | 20376.50 | 25824.90 | 36514.20 | 39304.40 |
| join_selective_topk | trixdb-file | 100x1 | 21257.10 | 27182.40 | 35554.10 | 37943.00 |
| join_selective_topk | sqlite-memory | 100x1 | 75.00 | 155.40 | 322.40 | 439.50 |
| join_selective_topk | sqlite-file | 100x1 | 79.90 | 128.10 | 247.70 | 370.40 |
| join_10k_x_2k | trixdb-memory | 100x1 | 20673.10 | 25099.20 | 34940.40 | 39875.80 |
| join_10k_x_2k | trixdb-file | 100x1 | 21471.30 | 25722.70 | 37789.10 | 41909.40 |
| join_10k_x_2k | sqlite-memory | 100x1 | 2532.50 | 3072.30 | 4900.80 | 5442.30 |
| join_10k_x_2k | sqlite-file | 100x1 | 2530.10 | 2950.60 | 5095.00 | 5769.40 |
| report_leftjoin_groupby_having | trixdb-memory | 100x1 | 8557.60 | 11713.20 | 17836.40 | 19148.70 |
| report_leftjoin_groupby_having | trixdb-file | 100x1 | 9363.40 | 13606.30 | 19294.80 | 19835.20 |
| report_leftjoin_groupby_having | sqlite-memory | 100x1 | 2821.30 | 3221.50 | 5305.70 | 5650.30 |
| report_leftjoin_groupby_having | sqlite-file | 100x1 | 2767.30 | 3340.50 | 5387.70 | 5705.20 |
| exists_semijoin | trixdb-memory | 100x1 | FAILED | | | |
| exists_semijoin | trixdb-file | 100x1 | FAILED | | | |
| exists_semijoin | sqlite-memory | 100x1 | 1384.00 | 1666.40 | 2830.70 | 3281.40 |
| exists_semijoin | sqlite-file | 100x1 | 1433.10 | 1652.20 | 2650.10 | 2898.30 |
| window_row_number | trixdb-memory | 100x1 | 5921.40 | 7518.90 | 11808.80 | 12442.80 |
| window_row_number | trixdb-file | 100x1 | 6346.50 | 8070.10 | 13562.70 | 13787.40 |
| window_row_number | sqlite-memory | 100x1 | 4768.30 | 6111.60 | 9812.50 | 11052.00 |
| window_row_number | sqlite-file | 100x1 | 4581.60 | 6365.10 | 9487.10 | 10279.90 |
| window_top3_per_group | trixdb-memory | 100x1 | 6171.80 | 7713.60 | 11877.90 | 12716.10 |
| window_top3_per_group | trixdb-file | 100x1 | 6638.80 | 8177.50 | 12819.40 | 14558.30 |
| window_top3_per_group | sqlite-memory | 100x1 | 4899.30 | 6107.60 | 9404.80 | 10142.20 |
| window_top3_per_group | sqlite-file | 100x1 | 4726.00 | 5983.10 | 9328.00 | 9903.90 |
| insert_single | trixdb-memory | 100x10 | 11.29 | 22.90 | 39.78 | 55.37 |
| insert_single | trixdb-file | 100x10 | 1048.96 | 1392.50 | 1881.43 | 2260.71 |
| insert_single | sqlite-memory | 100x10 | 3.71 | 7.50 | 12.33 | 20.25 |
| insert_single | sqlite-file | 100x10 | 701.89 | 862.26 | 1188.58 | 1576.22 |
| insert_single_read_committed | trixdb-memory | 100x10 | 12.51 | 24.75 | 39.65 | 42.67 |
| insert_single_read_committed | trixdb-file | 100x10 | 1138.77 | 1790.32 | 2104.29 | 2273.54 |
| insert_single_read_committed | sqlite-memory | 100x10 | 4.45 | 8.17 | 16.45 | 21.70 |
| insert_single_read_committed | sqlite-file | 100x10 | 700.36 | 983.46 | 1271.41 | 1611.91 |
| insert_batch_1000 | trixdb-memory | 100x1000 | 6.70 | 8.76 | 13.27 | 13.94 |
| insert_batch_1000 | trixdb-file | 100x1000 | 19.25 | 53.44 | 84.02 | 110.26 |
| insert_batch_1000 | sqlite-memory | 100x1000 | 0.95 | 1.56 | 2.54 | 3.49 |
| insert_batch_1000 | sqlite-file | 100x1000 | 2.76 | 7.32 | 26.38 | 39.18 |
| update_nonindexed | trixdb-memory | 100x10 | 8.67 | 18.01 | 29.75 | 56.87 |
| update_nonindexed | trixdb-file | 100x10 | 924.82 | 1155.29 | 1507.78 | 1717.93 |
| update_nonindexed | sqlite-memory | 100x10 | 2.30 | 4.95 | 7.66 | 13.38 |
| update_nonindexed | sqlite-file | 100x10 | 686.07 | 797.35 | 1014.11 | 2228.37 |
| update_indexed | trixdb-memory | 100x10 | 20.02 | 38.03 | 69.82 | 80.84 |
| update_indexed | trixdb-file | 100x10 | 1062.05 | 1441.12 | 2029.33 | 2615.14 |
| update_indexed | sqlite-memory | 100x10 | 4.22 | 7.62 | 15.46 | 18.50 |
| update_indexed | sqlite-file | 100x10 | 688.42 | 827.81 | 1165.53 | 2329.01 |
| delete_indexed_range | trixdb-memory | 100x2 | 320.70 | 405.75 | 702.40 | 787.55 |
| delete_indexed_range | trixdb-file | 100x2 | 2505.30 | 3195.20 | 4430.70 | 4749.35 |
| delete_indexed_range | sqlite-memory | 100x2 | 38.60 | 53.15 | 148.05 | 171.05 |
| delete_indexed_range | sqlite-file | 100x2 | 928.20 | 1154.90 | 2685.45 | 3677.35 |
| mixed_80_20_t1 | trixdb-memory | 40x400 | 4.70 | 7.47 | 11.93 | 14.88 |
| mixed_80_20_t1 | trixdb-file | 40x400 | 225.02 | 644.41 | 907.55 | 1163.33 |
| mixed_80_20_t1 | sqlite-memory | 40x400 | 0.99 | 2.45 | 4.76 | 5.98 |
| mixed_80_20_t1 | sqlite-file | 40x400 | 165.67 | 397.59 | 568.86 | 1049.26 |
| mixed_80_20_t4 | trixdb-memory | 40x400 | 3.82 | 6.66 | 10.03 | 11.42 |
| mixed_80_20_t4 | trixdb-file | 40x400 | 347.64 | 582.01 | 726.17 | 772.30 |
| mixed_80_20_t4 | sqlite-memory | 40x400 | 1.92 | 3.98 | 7.53 | 8.68 |
| mixed_80_20_t4 | sqlite-file | 40x400 | 539.51 | 954.01 | 1432.14 | 1688.01 |
| mixed_80_20_t8 | trixdb-memory | 40x400 | 4.34 | 6.79 | 9.50 | 10.05 |
| mixed_80_20_t8 | trixdb-file | 40x400 | 149.45 | 223.48 | 556.58 | 851.66 |
| mixed_80_20_t8 | sqlite-memory | 40x400 | 3.31 | 5.14 | 8.43 | 10.12 |
| mixed_80_20_t8 | sqlite-file | 40x400 | 302.87 | 784.09 | 1735.86 | 2199.96 |

## Failures and mismatches

- FAILED `exists_semijoin` on trixdb-memory: unsupported operation: subqueries are not supported in this execution context
- FAILED `exists_semijoin` on trixdb-file: unsupported operation: subqueries are not supported in this execution context

# TrixDB vs SQLite 3.54.1 (full run)

Ratio = trixdb time / sqlite time; above 1.00x means TrixDB is slower.

| workload | rows/op | mem p50 | mem min | file p50 | file min |
|---|---:|---:|---:|---:|---:|
| point_pk_prepared | 1.0 | 3.80x | 3.79x | 1.18x | 1.17x |
| point_pk_text | 1.0 | 3.39x | 3.29x | 1.08x | 1.09x |
| point_pk_literal_text | 1.0 | 1.58x | 1.55x | 0.95x | 0.94x |
| secondary_unique_lookup | 1.0 | 3.01x | 2.98x | 1.38x | 1.39x |
| secondary_multi_lookup | 5.6 | 2.93x | 2.85x | 1.76x | 1.77x |
| topk_range_filter | 25.0 | 2.22x | 2.24x | 2.62x | 2.67x |
| wide_projected_scan | 525.2 | 5.81x | 6.17x | 7.07x | 7.69x |
| join_selective_topk | 50.0 | 3.82x | 4.24x | 4.72x | 5.65x |
| join_10k_x_2k | 4340.0 | 3.23x | 3.21x | 3.23x | 3.21x |
| report_leftjoin_groupby_having | 4.0 | 5.34x | 5.30x | 5.60x | 5.87x |
| exists_semijoin | 742.8 | 1.90x | 1.77x | 2.09x | 2.17x |
| window_row_number | 4913.0 | 0.99x | 0.91x | 1.09x | 0.99x |
| window_top3_per_group | 3966.0 | 1.02x | 0.97x | 1.09x | 1.05x |
| insert_single | 1.0 | 3.74x | 4.02x | 1.21x | 1.15x |
| insert_single_read_committed | 1.0 | 4.10x | 3.71x | 1.22x | 1.15x |
| insert_single_snapshot | 1.0 | 3.36x | 3.23x | 1.20x | 1.19x |
| insert_batch_1000 | 1.0 | 5.70x | 7.48x | 8.15x | 6.77x |
| update_nonindexed | 1.0 | 4.37x | 4.25x | 1.08x | 1.11x |
| update_indexed | 1.0 | 4.18x | 4.79x | 1.20x | 1.16x |
| delete_indexed_range | 1.0 | 4.83x | 4.18x | 2.56x | 2.53x |
| mixed_80_20_t1 | 1.0 | 3.26x | 3.67x | 1.17x | 1.17x |
| mixed_80_20_t4 | 1.0 | 1.01x | 1.09x | 0.38x | 0.40x |
| mixed_80_20_t8 | 1.0 | 0.93x | 0.97x | 0.19x | 0.21x |

Microseconds per operation.

| workload | engine | samples x ops | min | p50 | p95 | p99 |
|---|---|---:|---:|---:|---:|---:|
| point_pk_prepared | trixdb-memory | 100x200 | 2.12 | 2.24 | 2.46 | 2.57 |
| point_pk_prepared | trixdb-file | 100x200 | 2.70 | 2.79 | 2.90 | 4.19 |
| point_pk_prepared | sqlite-memory | 100x200 | 0.56 | 0.59 | 0.65 | 0.96 |
| point_pk_prepared | sqlite-file | 100x200 | 2.31 | 2.36 | 2.49 | 3.22 |
| point_pk_text | trixdb-memory | 100x200 | 1.84 | 1.96 | 2.10 | 2.21 |
| point_pk_text | trixdb-file | 100x200 | 2.48 | 2.54 | 2.65 | 2.77 |
| point_pk_text | sqlite-memory | 100x200 | 0.56 | 0.58 | 0.63 | 0.68 |
| point_pk_text | sqlite-file | 100x200 | 2.28 | 2.34 | 2.42 | 2.46 |
| point_pk_literal_text | trixdb-memory | 100x200 | 2.92 | 3.04 | 3.24 | 3.38 |
| point_pk_literal_text | trixdb-file | 100x200 | 3.47 | 3.56 | 3.71 | 3.73 |
| point_pk_literal_text | sqlite-memory | 100x200 | 1.88 | 1.93 | 2.03 | 2.06 |
| point_pk_literal_text | sqlite-file | 100x200 | 3.67 | 3.75 | 3.87 | 4.03 |
| secondary_unique_lookup | trixdb-memory | 100x200 | 2.55 | 2.63 | 2.90 | 3.06 |
| secondary_unique_lookup | trixdb-file | 100x200 | 3.70 | 3.76 | 3.96 | 4.04 |
| secondary_unique_lookup | sqlite-memory | 100x200 | 0.86 | 0.87 | 0.93 | 1.02 |
| secondary_unique_lookup | sqlite-file | 100x200 | 2.67 | 2.72 | 2.82 | 2.98 |
| secondary_multi_lookup | trixdb-memory | 100x100 | 6.38 | 7.30 | 8.72 | 9.20 |
| secondary_multi_lookup | trixdb-file | 100x100 | 7.26 | 7.79 | 8.37 | 8.64 |
| secondary_multi_lookup | sqlite-memory | 100x100 | 2.24 | 2.49 | 2.93 | 3.07 |
| secondary_multi_lookup | sqlite-file | 100x100 | 4.11 | 4.43 | 4.87 | 5.10 |
| topk_range_filter | trixdb-memory | 100x10 | 20.76 | 21.76 | 22.79 | 23.40 |
| topk_range_filter | trixdb-file | 100x10 | 29.03 | 30.34 | 32.24 | 33.82 |
| topk_range_filter | sqlite-memory | 100x10 | 9.28 | 9.79 | 10.59 | 11.68 |
| topk_range_filter | sqlite-file | 100x10 | 10.86 | 11.60 | 13.38 | 23.05 |
| wide_projected_scan | trixdb-memory | 100x1 | 1787.10 | 1933.90 | 2313.00 | 2355.90 |
| wide_projected_scan | trixdb-file | 100x1 | 2226.10 | 2316.20 | 2496.00 | 2614.60 |
| wide_projected_scan | sqlite-memory | 100x1 | 289.70 | 333.10 | 423.60 | 452.60 |
| wide_projected_scan | sqlite-file | 100x1 | 289.30 | 327.70 | 425.80 | 433.90 |
| join_selective_topk | trixdb-memory | 100x1 | 282.50 | 342.60 | 609.30 | 745.30 |
| join_selective_topk | trixdb-file | 100x1 | 379.50 | 431.30 | 606.90 | 664.50 |
| join_selective_topk | sqlite-memory | 100x1 | 66.70 | 89.60 | 166.00 | 199.40 |
| join_selective_topk | sqlite-file | 100x1 | 67.20 | 91.30 | 151.10 | 162.90 |
| join_10k_x_2k | trixdb-memory | 100x1 | 7341.30 | 7638.40 | 8225.40 | 8786.40 |
| join_10k_x_2k | trixdb-file | 100x1 | 7447.60 | 7787.50 | 8372.70 | 8866.00 |
| join_10k_x_2k | sqlite-memory | 100x1 | 2283.90 | 2363.30 | 2429.40 | 2536.30 |
| join_10k_x_2k | sqlite-file | 100x1 | 2321.20 | 2414.50 | 2509.40 | 2722.40 |
| report_leftjoin_groupby_having | trixdb-memory | 100x1 | 13213.00 | 14345.30 | 15042.50 | 15235.40 |
| report_leftjoin_groupby_having | trixdb-file | 100x1 | 14620.70 | 14893.80 | 15353.30 | 15894.00 |
| report_leftjoin_groupby_having | sqlite-memory | 100x1 | 2494.60 | 2684.50 | 2742.40 | 3000.70 |
| report_leftjoin_groupby_having | sqlite-file | 100x1 | 2489.10 | 2658.30 | 2747.50 | 2796.10 |
| exists_semijoin | trixdb-memory | 100x1 | 2241.40 | 2647.70 | 2959.80 | 3004.60 |
| exists_semijoin | trixdb-file | 100x1 | 2772.00 | 2931.60 | 3082.30 | 3184.90 |
| exists_semijoin | sqlite-memory | 100x1 | 1268.60 | 1394.80 | 1513.70 | 1545.50 |
| exists_semijoin | sqlite-file | 100x1 | 1276.00 | 1404.00 | 1550.60 | 1572.50 |
| window_row_number | trixdb-memory | 100x1 | 3810.20 | 4302.20 | 5050.30 | 5260.70 |
| window_row_number | trixdb-file | 100x1 | 4125.90 | 4748.50 | 5052.40 | 5209.30 |
| window_row_number | sqlite-memory | 100x1 | 4180.80 | 4325.10 | 4506.40 | 4600.30 |
| window_row_number | sqlite-file | 100x1 | 4152.90 | 4342.30 | 4507.70 | 4784.00 |
| window_top3_per_group | trixdb-memory | 100x1 | 4105.90 | 4456.00 | 4732.80 | 4896.70 |
| window_top3_per_group | trixdb-file | 100x1 | 4420.80 | 4758.80 | 5155.40 | 5424.70 |
| window_top3_per_group | sqlite-memory | 100x1 | 4221.00 | 4355.70 | 4432.40 | 4494.20 |
| window_top3_per_group | sqlite-file | 100x1 | 4192.90 | 4360.50 | 4452.20 | 4604.70 |
| insert_single | trixdb-memory | 100x10 | 14.50 | 23.87 | 30.07 | 30.97 |
| insert_single | trixdb-file | 100x10 | 977.65 | 1067.82 | 1351.08 | 1555.37 |
| insert_single | sqlite-memory | 100x10 | 3.61 | 6.39 | 9.40 | 9.97 |
| insert_single | sqlite-file | 100x10 | 848.66 | 885.23 | 939.63 | 1269.22 |
| insert_single_read_committed | trixdb-memory | 100x10 | 14.75 | 24.04 | 30.89 | 32.96 |
| insert_single_read_committed | trixdb-file | 100x10 | 975.52 | 1079.95 | 1167.95 | 1552.65 |
| insert_single_read_committed | sqlite-memory | 100x10 | 3.98 | 5.87 | 9.69 | 11.11 |
| insert_single_read_committed | sqlite-file | 100x10 | 848.51 | 885.12 | 957.88 | 1350.96 |
| insert_single_snapshot | trixdb-memory | 100x10 | 12.86 | 21.21 | 27.18 | 28.32 |
| insert_single_snapshot | trixdb-file | 100x10 | 987.97 | 1056.42 | 1310.14 | 1414.51 |
| insert_single_snapshot | sqlite-memory | 100x10 | 3.98 | 6.32 | 9.35 | 13.06 |
| insert_single_snapshot | sqlite-file | 100x10 | 831.40 | 883.26 | 929.89 | 1206.79 |
| insert_batch_1000 | trixdb-memory | 100x1000 | 6.87 | 8.10 | 9.13 | 10.04 |
| insert_batch_1000 | trixdb-file | 100x1000 | 13.06 | 27.58 | 34.44 | 36.81 |
| insert_batch_1000 | sqlite-memory | 100x1000 | 0.92 | 1.42 | 1.88 | 2.15 |
| insert_batch_1000 | sqlite-file | 100x1000 | 1.93 | 3.38 | 13.18 | 15.93 |
| update_nonindexed | trixdb-memory | 100x10 | 9.77 | 16.47 | 22.50 | 23.74 |
| update_nonindexed | trixdb-file | 100x10 | 995.02 | 1077.44 | 1289.75 | 1399.60 |
| update_nonindexed | sqlite-memory | 100x10 | 2.30 | 3.77 | 4.97 | 5.46 |
| update_nonindexed | sqlite-file | 100x10 | 896.87 | 998.95 | 1039.58 | 1788.99 |
| update_indexed | trixdb-memory | 100x10 | 20.50 | 30.34 | 39.99 | 41.15 |
| update_indexed | trixdb-file | 100x10 | 981.48 | 1066.80 | 1179.32 | 1454.18 |
| update_indexed | sqlite-memory | 100x10 | 4.28 | 7.26 | 8.81 | 10.54 |
| update_indexed | sqlite-file | 100x10 | 844.35 | 888.82 | 945.73 | 1329.45 |
| delete_indexed_range | trixdb-memory | 100x2 | 184.20 | 274.40 | 352.00 | 366.95 |
| delete_indexed_range | trixdb-file | 100x2 | 2477.40 | 2966.50 | 3619.70 | 5213.00 |
| delete_indexed_range | sqlite-memory | 100x2 | 44.05 | 56.80 | 86.25 | 90.35 |
| delete_indexed_range | sqlite-file | 100x2 | 978.75 | 1160.90 | 2600.50 | 5503.35 |
| mixed_80_20_t1 | trixdb-memory | 40x400 | 4.63 | 5.11 | 6.16 | 6.26 |
| mixed_80_20_t1 | trixdb-file | 40x400 | 219.99 | 223.37 | 235.56 | 243.31 |
| mixed_80_20_t1 | sqlite-memory | 40x400 | 1.26 | 1.57 | 2.06 | 2.14 |
| mixed_80_20_t1 | sqlite-file | 40x400 | 187.49 | 191.52 | 204.09 | 211.65 |
| mixed_80_20_t4 | trixdb-memory | 40x400 | 2.91 | 3.41 | 4.23 | 4.51 |
| mixed_80_20_t4 | trixdb-file | 40x400 | 105.02 | 117.15 | 145.68 | 182.09 |
| mixed_80_20_t4 | sqlite-memory | 40x400 | 2.66 | 3.39 | 4.03 | 4.44 |
| mixed_80_20_t4 | sqlite-file | 40x400 | 259.70 | 307.67 | 323.21 | 325.46 |
| mixed_80_20_t8 | trixdb-memory | 40x400 | 3.15 | 3.55 | 4.50 | 4.56 |
| mixed_80_20_t8 | trixdb-file | 40x400 | 68.56 | 81.54 | 121.02 | 129.31 |
| mixed_80_20_t8 | sqlite-memory | 40x400 | 3.26 | 3.82 | 4.39 | 5.43 |
| mixed_80_20_t8 | sqlite-file | 40x400 | 329.07 | 424.44 | 438.43 | 477.24 |

## Failures and mismatches

None.

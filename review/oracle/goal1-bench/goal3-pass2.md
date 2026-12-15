# TrixDB vs SQLite 3.54.1 (full run)

Ratio = trixdb time / sqlite time; above 1.00x means TrixDB is slower.

| workload | rows/op | mem p50 | mem min | file p50 | file min |
|---|---:|---:|---:|---:|---:|
| point_pk_prepared | 1.0 | 3.58x | 3.63x | 1.23x | 1.26x |
| point_pk_text | 1.0 | 3.71x | 4.01x | 1.32x | 1.32x |
| point_pk_literal_text | 1.0 | 1.85x | 1.89x | 1.18x | 1.21x |
| secondary_unique_lookup | 1.0 | 3.17x | 3.16x | 1.54x | 1.59x |
| secondary_multi_lookup | 5.6 | 5.30x | 6.28x | 3.47x | 3.82x |
| topk_range_filter | 25.0 | 5.59x | 5.80x | 5.00x | 5.39x |
| wide_projected_scan | 525.2 | 4.43x | 4.56x | 5.63x | 6.42x |
| join_selective_topk | 50.0 | 3.64x | 4.30x | 4.80x | 5.50x |
| join_10k_x_2k | 4340.0 | 2.33x | 2.27x | 2.46x | 2.44x |
| report_leftjoin_groupby_having | 4.0 | 2.39x | 2.11x | 2.65x | 2.37x |
| exists_semijoin | 742.8 | 1.15x | 1.12x | 1.52x | 1.55x |
| window_row_number | 4913.0 | 0.99x | 0.90x | 1.02x | 1.02x |
| window_top3_per_group | 3966.0 | 0.95x | 0.93x | 1.05x | 1.06x |
| insert_single | 1.0 | 3.49x | 3.57x | 1.54x | 1.42x |
| insert_single_read_committed | 1.0 | 4.05x | 3.79x | 1.55x | 1.49x |
| insert_batch_1000 | 1.0 | 6.11x | 5.95x | 7.17x | 7.67x |
| update_nonindexed | 1.0 | 5.34x | 4.74x | 1.43x | 1.35x |
| update_indexed | 1.0 | 5.83x | 4.42x | 1.76x | 1.67x |
| delete_indexed_range | 1.0 | 3.59x | 3.88x | 1.26x | 2.44x |
| mixed_80_20_t1 | 1.0 | 2.57x | 3.39x | 1.60x | 1.18x |
| mixed_80_20_t4 | 1.0 | 2.00x | 1.84x | 0.72x | 0.60x |
| mixed_80_20_t8 | 1.0 | 1.48x | 2.10x | 0.29x | 0.38x |

Microseconds per operation.

| workload | engine | samples x ops | min | p50 | p95 | p99 |
|---|---|---:|---:|---:|---:|---:|
| point_pk_prepared | trixdb-memory | 100x200 | 2.29 | 2.54 | 2.98 | 3.22 |
| point_pk_prepared | trixdb-file | 100x200 | 2.96 | 3.12 | 4.01 | 4.69 |
| point_pk_prepared | sqlite-memory | 100x200 | 0.63 | 0.71 | 0.97 | 1.20 |
| point_pk_prepared | sqlite-file | 100x200 | 2.35 | 2.54 | 2.94 | 4.64 |
| point_pk_text | trixdb-memory | 100x200 | 2.63 | 2.92 | 4.07 | 6.08 |
| point_pk_text | trixdb-file | 100x200 | 3.27 | 3.57 | 4.67 | 5.88 |
| point_pk_text | sqlite-memory | 100x200 | 0.66 | 0.79 | 0.99 | 1.15 |
| point_pk_text | sqlite-file | 100x200 | 2.47 | 2.70 | 3.39 | 4.10 |
| point_pk_literal_text | trixdb-memory | 100x200 | 4.47 | 4.74 | 6.07 | 7.18 |
| point_pk_literal_text | trixdb-file | 100x200 | 5.18 | 5.47 | 6.44 | 7.05 |
| point_pk_literal_text | sqlite-memory | 100x200 | 2.36 | 2.56 | 3.67 | 4.42 |
| point_pk_literal_text | sqlite-file | 100x200 | 4.29 | 4.64 | 5.81 | 7.96 |
| secondary_unique_lookup | trixdb-memory | 100x200 | 3.20 | 3.53 | 4.33 | 4.64 |
| secondary_unique_lookup | trixdb-file | 100x200 | 4.49 | 4.78 | 5.73 | 7.04 |
| secondary_unique_lookup | sqlite-memory | 100x200 | 1.01 | 1.11 | 1.31 | 1.76 |
| secondary_unique_lookup | sqlite-file | 100x200 | 2.82 | 3.10 | 3.89 | 4.73 |
| secondary_multi_lookup | trixdb-memory | 100x100 | 17.61 | 20.00 | 26.39 | 29.40 |
| secondary_multi_lookup | trixdb-file | 100x100 | 18.28 | 20.23 | 27.28 | 31.84 |
| secondary_multi_lookup | sqlite-memory | 100x100 | 2.81 | 3.77 | 4.52 | 6.49 |
| secondary_multi_lookup | sqlite-file | 100x100 | 4.79 | 5.83 | 7.79 | 10.44 |
| topk_range_filter | trixdb-memory | 100x10 | 61.85 | 67.82 | 102.94 | 119.96 |
| topk_range_filter | trixdb-file | 100x10 | 67.64 | 73.15 | 133.59 | 183.25 |
| topk_range_filter | sqlite-memory | 100x10 | 10.66 | 12.14 | 18.81 | 27.59 |
| topk_range_filter | sqlite-file | 100x10 | 12.54 | 14.64 | 24.83 | 37.48 |
| wide_projected_scan | trixdb-memory | 100x1 | 1679.70 | 1878.60 | 2411.40 | 2969.10 |
| wide_projected_scan | trixdb-file | 100x1 | 2233.90 | 2411.20 | 2874.50 | 3126.50 |
| wide_projected_scan | sqlite-memory | 100x1 | 368.20 | 423.80 | 545.10 | 795.60 |
| wide_projected_scan | sqlite-file | 100x1 | 348.10 | 428.60 | 507.10 | 573.20 |
| join_selective_topk | trixdb-memory | 100x1 | 379.30 | 431.70 | 788.90 | 972.80 |
| join_selective_topk | trixdb-file | 100x1 | 500.10 | 566.90 | 972.60 | 1234.90 |
| join_selective_topk | sqlite-memory | 100x1 | 88.20 | 118.70 | 248.60 | 318.90 |
| join_selective_topk | sqlite-file | 100x1 | 90.90 | 118.10 | 205.00 | 401.90 |
| join_10k_x_2k | trixdb-memory | 100x1 | 6198.20 | 7166.60 | 8185.20 | 8608.70 |
| join_10k_x_2k | trixdb-file | 100x1 | 6781.50 | 7731.10 | 8858.80 | 9330.80 |
| join_10k_x_2k | sqlite-memory | 100x1 | 2728.80 | 3076.20 | 3502.70 | 3732.70 |
| join_10k_x_2k | sqlite-file | 100x1 | 2777.10 | 3145.30 | 3622.60 | 3792.40 |
| report_leftjoin_groupby_having | trixdb-memory | 100x1 | 6453.60 | 8028.60 | 9402.60 | 10250.20 |
| report_leftjoin_groupby_having | trixdb-file | 100x1 | 7120.00 | 8818.60 | 10179.80 | 11169.50 |
| report_leftjoin_groupby_having | sqlite-memory | 100x1 | 3062.50 | 3362.30 | 3957.00 | 4206.40 |
| report_leftjoin_groupby_having | sqlite-file | 100x1 | 3004.60 | 3322.50 | 3823.70 | 4374.10 |
| exists_semijoin | trixdb-memory | 100x1 | 1775.30 | 2119.80 | 2535.30 | 2629.70 |
| exists_semijoin | trixdb-file | 100x1 | 2440.30 | 2802.90 | 3254.60 | 3402.20 |
| exists_semijoin | sqlite-memory | 100x1 | 1581.40 | 1839.10 | 2169.00 | 2339.30 |
| exists_semijoin | sqlite-file | 100x1 | 1572.60 | 1842.50 | 2248.00 | 2417.30 |
| window_row_number | trixdb-memory | 100x1 | 4514.80 | 5339.90 | 6293.00 | 6870.00 |
| window_row_number | trixdb-file | 100x1 | 5163.30 | 5650.30 | 6564.60 | 6863.90 |
| window_row_number | sqlite-memory | 100x1 | 5021.80 | 5374.30 | 6577.10 | 6845.70 |
| window_row_number | sqlite-file | 100x1 | 5085.60 | 5546.80 | 6378.10 | 6677.90 |
| window_top3_per_group | trixdb-memory | 100x1 | 4768.90 | 5353.30 | 6263.80 | 6416.60 |
| window_top3_per_group | trixdb-file | 100x1 | 5438.30 | 6000.60 | 7073.80 | 7569.40 |
| window_top3_per_group | sqlite-memory | 100x1 | 5148.40 | 5648.10 | 6381.20 | 6867.50 |
| window_top3_per_group | sqlite-file | 100x1 | 5109.30 | 5692.40 | 6470.70 | 6630.60 |
| insert_single | trixdb-memory | 100x10 | 12.07 | 18.73 | 32.63 | 56.18 |
| insert_single | trixdb-file | 100x10 | 975.99 | 1159.78 | 1587.73 | 1838.63 |
| insert_single | sqlite-memory | 100x10 | 3.38 | 5.37 | 10.89 | 15.71 |
| insert_single | sqlite-file | 100x10 | 686.37 | 754.16 | 1118.25 | 1338.65 |
| insert_single_read_committed | trixdb-memory | 100x10 | 14.27 | 21.90 | 44.16 | 61.49 |
| insert_single_read_committed | trixdb-file | 100x10 | 1006.99 | 1149.56 | 1321.94 | 1819.61 |
| insert_single_read_committed | sqlite-memory | 100x10 | 3.77 | 5.41 | 10.23 | 16.72 |
| insert_single_read_committed | sqlite-file | 100x10 | 673.79 | 743.56 | 1023.07 | 1411.37 |
| insert_batch_1000 | trixdb-memory | 100x1000 | 5.90 | 8.43 | 10.05 | 11.41 |
| insert_batch_1000 | trixdb-file | 100x1000 | 18.22 | 49.07 | 92.32 | 223.34 |
| insert_batch_1000 | sqlite-memory | 100x1000 | 0.99 | 1.38 | 1.96 | 2.48 |
| insert_batch_1000 | sqlite-file | 100x1000 | 2.38 | 6.84 | 25.34 | 60.27 |
| update_nonindexed | trixdb-memory | 100x10 | 10.37 | 18.32 | 35.33 | 44.34 |
| update_nonindexed | trixdb-file | 100x10 | 900.54 | 1044.90 | 1306.12 | 1706.85 |
| update_nonindexed | sqlite-memory | 100x10 | 2.19 | 3.43 | 7.58 | 15.30 |
| update_nonindexed | sqlite-file | 100x10 | 667.49 | 728.57 | 865.79 | 1328.47 |
| update_indexed | trixdb-memory | 100x10 | 18.49 | 35.56 | 67.88 | 82.38 |
| update_indexed | trixdb-file | 100x10 | 1141.64 | 1384.63 | 4846.67 | 12088.79 |
| update_indexed | sqlite-memory | 100x10 | 4.18 | 6.10 | 15.02 | 32.62 |
| update_indexed | sqlite-file | 100x10 | 684.65 | 786.65 | 3135.69 | 4056.88 |
| delete_indexed_range | trixdb-memory | 100x2 | 156.95 | 203.00 | 365.40 | 478.90 |
| delete_indexed_range | trixdb-file | 100x2 | 2492.85 | 5116.50 | 8686.95 | 10332.70 |
| delete_indexed_range | sqlite-memory | 100x2 | 40.40 | 56.50 | 116.55 | 141.00 |
| delete_indexed_range | sqlite-file | 100x2 | 1023.25 | 4075.65 | 9563.05 | 30772.15 |
| mixed_80_20_t1 | trixdb-memory | 40x400 | 4.02 | 5.60 | 9.88 | 12.85 |
| mixed_80_20_t1 | trixdb-file | 40x400 | 631.08 | 1038.12 | 1246.22 | 1351.15 |
| mixed_80_20_t1 | sqlite-memory | 40x400 | 1.18 | 2.18 | 3.23 | 3.58 |
| mixed_80_20_t1 | sqlite-file | 40x400 | 536.87 | 650.12 | 951.89 | 1081.94 |
| mixed_80_20_t4 | trixdb-memory | 40x400 | 3.34 | 5.55 | 9.72 | 10.39 |
| mixed_80_20_t4 | trixdb-file | 40x400 | 187.74 | 606.41 | 794.47 | 905.16 |
| mixed_80_20_t4 | sqlite-memory | 40x400 | 1.81 | 2.77 | 5.16 | 8.16 |
| mixed_80_20_t4 | sqlite-file | 40x400 | 311.90 | 843.26 | 1660.04 | 2028.37 |
| mixed_80_20_t8 | trixdb-memory | 40x400 | 4.38 | 5.60 | 8.34 | 8.87 |
| mixed_80_20_t8 | trixdb-file | 40x400 | 158.11 | 370.68 | 554.58 | 719.52 |
| mixed_80_20_t8 | sqlite-memory | 40x400 | 2.08 | 3.79 | 6.08 | 7.52 |
| mixed_80_20_t8 | sqlite-file | 40x400 | 417.86 | 1295.88 | 1958.72 | 2137.57 |

## Failures and mismatches

None.

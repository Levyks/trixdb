# TrixDB vs SQLite 3.54.1 (full run)

Ratio = trixdb time / sqlite time; above 1.00x means TrixDB is slower.

| workload | rows/op | mem p50 | mem min | file p50 | file min |
|---|---:|---:|---:|---:|---:|
| point_pk_prepared | 1.0 | 2.37x | 2.41x | 0.91x | 0.92x |
| point_pk_text | 1.0 | 2.49x | 2.49x | 0.96x | 0.98x |
| point_pk_literal_text | 1.0 | 1.49x | 1.50x | 0.96x | 1.02x |
| secondary_unique_lookup | 1.0 | 2.06x | 1.99x | 1.14x | 1.15x |
| secondary_multi_lookup | 5.6 | 2.58x | 2.62x | 1.67x | 1.77x |
| topk_range_filter | 25.0 | 2.23x | 2.26x | 2.21x | 2.26x |
| wide_projected_scan | 525.2 | 4.49x | 4.79x | 6.14x | 6.75x |
| join_selective_topk | 50.0 | 3.25x | 3.88x | 4.60x | 5.12x |
| join_10k_x_2k | 4340.0 | 2.35x | 2.26x | 2.52x | 2.51x |
| report_leftjoin_groupby_having | 4.0 | 1.96x | 1.76x | 2.24x | 2.07x |
| exists_semijoin | 742.8 | 1.17x | 1.14x | 1.64x | 1.60x |
| window_row_number | 4913.0 | 0.94x | 0.88x | 1.01x | 1.01x |
| window_top3_per_group | 3966.0 | 0.90x | 0.89x | 1.07x | 1.04x |
| insert_single | 1.0 | 3.40x | 3.39x | 1.52x | 1.46x |
| insert_single_read_committed | 1.0 | 3.32x | 2.99x | 1.50x | 1.49x |
| insert_batch_1000 | 1.0 | 5.60x | 6.22x | 7.95x | 7.14x |
| update_nonindexed | 1.0 | 4.42x | 4.28x | 2.09x | 1.31x |
| update_indexed | 1.0 | 4.72x | 4.05x | 1.50x | 1.75x |
| delete_indexed_range | 1.0 | 3.75x | 3.38x | 1.66x | 2.66x |
| mixed_80_20_t1 | 1.0 | 2.71x | 3.15x | 1.54x | 1.42x |
| mixed_80_20_t4 | 1.0 | 1.65x | 1.80x | 0.56x | 0.58x |
| mixed_80_20_t8 | 1.0 | 1.50x | 1.89x | 0.30x | 0.44x |

Microseconds per operation.

| workload | engine | samples x ops | min | p50 | p95 | p99 |
|---|---|---:|---:|---:|---:|---:|
| point_pk_prepared | trixdb-memory | 100x200 | 1.61 | 1.86 | 2.77 | 4.17 |
| point_pk_prepared | trixdb-file | 100x200 | 2.24 | 2.51 | 3.48 | 4.01 |
| point_pk_prepared | sqlite-memory | 100x200 | 0.67 | 0.78 | 1.22 | 1.70 |
| point_pk_prepared | sqlite-file | 100x200 | 2.45 | 2.77 | 3.67 | 4.99 |
| point_pk_text | trixdb-memory | 100x200 | 1.73 | 1.98 | 2.77 | 3.43 |
| point_pk_text | trixdb-file | 100x200 | 2.48 | 2.70 | 3.39 | 4.27 |
| point_pk_text | sqlite-memory | 100x200 | 0.69 | 0.79 | 1.19 | 1.81 |
| point_pk_text | sqlite-file | 100x200 | 2.52 | 2.82 | 3.71 | 4.00 |
| point_pk_literal_text | trixdb-memory | 100x200 | 3.54 | 3.85 | 4.84 | 5.82 |
| point_pk_literal_text | trixdb-file | 100x200 | 4.25 | 4.47 | 5.39 | 6.12 |
| point_pk_literal_text | sqlite-memory | 100x200 | 2.36 | 2.58 | 3.03 | 3.98 |
| point_pk_literal_text | sqlite-file | 100x200 | 4.18 | 4.65 | 6.56 | 8.50 |
| secondary_unique_lookup | trixdb-memory | 100x200 | 2.02 | 2.24 | 2.90 | 3.49 |
| secondary_unique_lookup | trixdb-file | 100x200 | 3.41 | 3.61 | 4.56 | 4.89 |
| secondary_unique_lookup | sqlite-memory | 100x200 | 1.01 | 1.09 | 1.65 | 2.53 |
| secondary_unique_lookup | sqlite-file | 100x200 | 2.97 | 3.17 | 3.89 | 4.53 |
| secondary_multi_lookup | trixdb-memory | 100x100 | 7.53 | 9.61 | 14.94 | 19.15 |
| secondary_multi_lookup | trixdb-file | 100x100 | 8.75 | 10.06 | 16.40 | 19.62 |
| secondary_multi_lookup | sqlite-memory | 100x100 | 2.88 | 3.73 | 5.59 | 7.36 |
| secondary_multi_lookup | sqlite-file | 100x100 | 4.94 | 6.01 | 7.76 | 13.97 |
| topk_range_filter | trixdb-memory | 100x10 | 23.88 | 25.61 | 33.45 | 51.62 |
| topk_range_filter | trixdb-file | 100x10 | 28.65 | 30.41 | 44.49 | 54.84 |
| topk_range_filter | sqlite-memory | 100x10 | 10.56 | 11.47 | 19.51 | 30.87 |
| topk_range_filter | sqlite-file | 100x10 | 12.69 | 13.74 | 17.91 | 35.97 |
| wide_projected_scan | trixdb-memory | 100x1 | 1743.50 | 1931.40 | 2321.90 | 3008.00 |
| wide_projected_scan | trixdb-file | 100x1 | 2414.50 | 2638.60 | 3158.00 | 3758.60 |
| wide_projected_scan | sqlite-memory | 100x1 | 363.90 | 430.60 | 537.00 | 588.40 |
| wide_projected_scan | sqlite-file | 100x1 | 357.50 | 429.70 | 544.00 | 686.30 |
| join_selective_topk | trixdb-memory | 100x1 | 338.70 | 385.20 | 549.60 | 686.20 |
| join_selective_topk | trixdb-file | 100x1 | 458.10 | 516.10 | 755.50 | 934.30 |
| join_selective_topk | sqlite-memory | 100x1 | 87.20 | 118.60 | 176.40 | 209.60 |
| join_selective_topk | sqlite-file | 100x1 | 89.40 | 112.10 | 152.60 | 183.00 |
| join_10k_x_2k | trixdb-memory | 100x1 | 6225.20 | 7111.90 | 8128.60 | 8506.10 |
| join_10k_x_2k | trixdb-file | 100x1 | 6984.90 | 7719.40 | 8855.60 | 9437.50 |
| join_10k_x_2k | sqlite-memory | 100x1 | 2760.60 | 3023.20 | 3648.10 | 3879.20 |
| join_10k_x_2k | sqlite-file | 100x1 | 2778.10 | 3063.20 | 3627.50 | 4734.90 |
| report_leftjoin_groupby_having | trixdb-memory | 100x1 | 5537.80 | 6899.30 | 8773.10 | 9504.90 |
| report_leftjoin_groupby_having | trixdb-file | 100x1 | 6350.10 | 7705.50 | 8988.30 | 9317.20 |
| report_leftjoin_groupby_having | sqlite-memory | 100x1 | 3143.50 | 3515.70 | 4235.80 | 5135.60 |
| report_leftjoin_groupby_having | sqlite-file | 100x1 | 3070.80 | 3444.70 | 4039.00 | 4365.30 |
| exists_semijoin | trixdb-memory | 100x1 | 1898.00 | 2183.50 | 2627.80 | 3006.90 |
| exists_semijoin | trixdb-file | 100x1 | 2631.70 | 3044.20 | 3369.40 | 3566.90 |
| exists_semijoin | sqlite-memory | 100x1 | 1668.30 | 1865.30 | 2249.20 | 2551.40 |
| exists_semijoin | sqlite-file | 100x1 | 1645.70 | 1853.00 | 2226.30 | 2388.30 |
| window_row_number | trixdb-memory | 100x1 | 4488.50 | 5332.50 | 6454.90 | 6810.70 |
| window_row_number | trixdb-file | 100x1 | 5142.80 | 5628.10 | 6733.80 | 6895.80 |
| window_row_number | sqlite-memory | 100x1 | 5091.20 | 5662.80 | 6342.20 | 6703.00 |
| window_row_number | sqlite-file | 100x1 | 5085.90 | 5565.90 | 6362.00 | 6629.70 |
| window_top3_per_group | trixdb-memory | 100x1 | 4608.00 | 5078.60 | 6265.80 | 6610.10 |
| window_top3_per_group | trixdb-file | 100x1 | 5285.60 | 5883.80 | 6811.30 | 7387.70 |
| window_top3_per_group | sqlite-memory | 100x1 | 5152.00 | 5630.20 | 6478.70 | 6630.80 |
| window_top3_per_group | sqlite-file | 100x1 | 5105.50 | 5478.00 | 6360.90 | 6796.30 |
| insert_single | trixdb-memory | 100x10 | 11.83 | 18.14 | 33.46 | 43.29 |
| insert_single | trixdb-file | 100x10 | 1029.12 | 1264.11 | 1572.62 | 1972.63 |
| insert_single | sqlite-memory | 100x10 | 3.49 | 5.33 | 10.46 | 23.88 |
| insert_single | sqlite-file | 100x10 | 704.59 | 829.26 | 1069.98 | 1408.13 |
| insert_single_read_committed | trixdb-memory | 100x10 | 11.68 | 18.87 | 33.56 | 67.74 |
| insert_single_read_committed | trixdb-file | 100x10 | 996.23 | 1118.35 | 1578.93 | 1759.96 |
| insert_single_read_committed | sqlite-memory | 100x10 | 3.90 | 5.69 | 10.09 | 20.58 |
| insert_single_read_committed | sqlite-file | 100x10 | 669.12 | 745.15 | 1014.61 | 1539.51 |
| insert_batch_1000 | trixdb-memory | 100x1000 | 6.26 | 7.60 | 8.82 | 9.62 |
| insert_batch_1000 | trixdb-file | 100x1000 | 16.73 | 41.61 | 82.92 | 85.94 |
| insert_batch_1000 | sqlite-memory | 100x1000 | 1.01 | 1.36 | 1.91 | 4.31 |
| insert_batch_1000 | sqlite-file | 100x1000 | 2.34 | 5.24 | 42.22 | 81.91 |
| update_nonindexed | trixdb-memory | 100x10 | 9.92 | 20.12 | 42.61 | 62.84 |
| update_nonindexed | trixdb-file | 100x10 | 897.88 | 2054.46 | 4684.93 | 6701.43 |
| update_nonindexed | sqlite-memory | 100x10 | 2.32 | 4.55 | 9.37 | 17.37 |
| update_nonindexed | sqlite-file | 100x10 | 687.72 | 983.32 | 3670.15 | 4135.86 |
| update_indexed | trixdb-memory | 100x10 | 17.23 | 35.43 | 77.37 | 98.45 |
| update_indexed | trixdb-file | 100x10 | 1384.16 | 4035.95 | 6668.25 | 15313.42 |
| update_indexed | sqlite-memory | 100x10 | 4.25 | 7.50 | 14.02 | 26.80 |
| update_indexed | sqlite-file | 100x10 | 789.66 | 2687.30 | 5025.07 | 6062.51 |
| delete_indexed_range | trixdb-memory | 100x2 | 143.95 | 200.55 | 349.15 | 518.70 |
| delete_indexed_range | trixdb-file | 100x2 | 2792.10 | 5389.20 | 9278.65 | 10804.35 |
| delete_indexed_range | sqlite-memory | 100x2 | 42.60 | 53.55 | 94.35 | 116.95 |
| delete_indexed_range | sqlite-file | 100x2 | 1051.40 | 3245.70 | 7652.05 | 9326.15 |
| mixed_80_20_t1 | trixdb-memory | 40x400 | 3.47 | 4.03 | 5.18 | 6.01 |
| mixed_80_20_t1 | trixdb-file | 40x400 | 222.58 | 269.83 | 961.18 | 1789.15 |
| mixed_80_20_t1 | sqlite-memory | 40x400 | 1.10 | 1.48 | 3.01 | 3.21 |
| mixed_80_20_t1 | sqlite-file | 40x400 | 156.27 | 175.61 | 845.38 | 940.53 |
| mixed_80_20_t4 | trixdb-memory | 40x400 | 3.16 | 4.23 | 5.93 | 6.67 |
| mixed_80_20_t4 | trixdb-file | 40x400 | 154.49 | 198.21 | 243.61 | 261.50 |
| mixed_80_20_t4 | sqlite-memory | 40x400 | 1.75 | 2.56 | 3.38 | 5.01 |
| mixed_80_20_t4 | sqlite-file | 40x400 | 266.83 | 355.00 | 526.33 | 581.62 |
| mixed_80_20_t8 | trixdb-memory | 40x400 | 4.35 | 5.27 | 6.59 | 8.56 |
| mixed_80_20_t8 | trixdb-file | 40x400 | 129.20 | 176.29 | 501.47 | 585.03 |
| mixed_80_20_t8 | sqlite-memory | 40x400 | 2.30 | 3.51 | 5.70 | 6.91 |
| mixed_80_20_t8 | sqlite-file | 40x400 | 292.31 | 596.53 | 1763.44 | 1779.97 |

## Failures and mismatches

None.

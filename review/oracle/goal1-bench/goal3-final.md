# TrixDB vs SQLite 3.54.1 (full run)

Ratio = trixdb time / sqlite time; above 1.00x means TrixDB is slower.

| workload | rows/op | mem p50 | mem min | file p50 | file min |
|---|---:|---:|---:|---:|---:|
| point_pk_prepared | 1.0 | 4.59x | 5.00x | 1.59x | 1.67x |
| point_pk_text | 1.0 | 4.85x | 5.13x | 1.57x | 1.71x |
| point_pk_literal_text | 1.0 | 8.10x | 8.33x | 4.78x | 4.96x |
| secondary_unique_lookup | 1.0 | 4.79x | 4.78x | 2.03x | 2.15x |
| secondary_multi_lookup | 5.6 | 6.42x | 6.97x | 4.14x | 4.34x |
| topk_range_filter | 25.0 | 5.71x | 6.07x | 5.30x | 5.65x |
| wide_projected_scan | 525.2 | 4.34x | 4.69x | 5.52x | 6.27x |
| join_selective_topk | 50.0 | 3.82x | 4.40x | 4.81x | 5.41x |
| join_10k_x_2k | 4340.0 | 2.12x | 2.10x | 2.26x | 2.23x |
| report_leftjoin_groupby_having | 4.0 | 2.88x | 2.64x | 3.19x | 2.85x |
| exists_semijoin | 742.8 | 1.11x | 1.04x | 1.48x | 1.45x |
| window_row_number | 4913.0 | 0.90x | 0.88x | 0.99x | 0.96x |
| window_top3_per_group | 3966.0 | 0.93x | 0.90x | 1.03x | 1.00x |
| insert_single | 1.0 | 3.09x | 3.40x | 1.52x | 1.45x |
| insert_single_read_committed | 1.0 | 4.03x | 3.43x | 1.51x | 1.40x |
| insert_batch_1000 | 1.0 | 5.82x | 7.20x | 6.92x | 7.75x |
| update_nonindexed | 1.0 | 4.65x | 3.67x | 1.59x | 1.46x |
| update_indexed | 1.0 | 4.29x | 4.30x | 1.66x | 1.48x |
| delete_indexed_range | 1.0 | 3.14x | 3.71x | 1.20x | 2.46x |
| mixed_80_20_t1 | 1.0 | 3.68x | 4.23x | 1.44x | 1.44x |
| mixed_80_20_t4 | 1.0 | 1.97x | 1.89x | 0.76x | 0.60x |
| mixed_80_20_t8 | 1.0 | 1.79x | 1.99x | 0.38x | 0.39x |

Microseconds per operation.

| workload | engine | samples x ops | min | p50 | p95 | p99 |
|---|---|---:|---:|---:|---:|---:|
| point_pk_prepared | trixdb-memory | 100x200 | 2.88 | 3.32 | 3.80 | 4.68 |
| point_pk_prepared | trixdb-file | 100x200 | 3.61 | 4.10 | 5.44 | 6.73 |
| point_pk_prepared | sqlite-memory | 100x200 | 0.58 | 0.72 | 0.92 | 1.46 |
| point_pk_prepared | sqlite-file | 100x200 | 2.16 | 2.59 | 3.37 | 4.19 |
| point_pk_text | trixdb-memory | 100x200 | 3.57 | 3.86 | 4.69 | 7.63 |
| point_pk_text | trixdb-file | 100x200 | 4.28 | 4.68 | 5.83 | 6.53 |
| point_pk_text | sqlite-memory | 100x200 | 0.70 | 0.80 | 0.98 | 1.88 |
| point_pk_text | sqlite-file | 100x200 | 2.50 | 2.98 | 3.67 | 4.09 |
| point_pk_literal_text | trixdb-memory | 100x200 | 19.65 | 21.62 | 25.63 | 27.37 |
| point_pk_literal_text | trixdb-file | 100x200 | 20.78 | 22.66 | 25.64 | 30.35 |
| point_pk_literal_text | sqlite-memory | 100x200 | 2.36 | 2.67 | 3.35 | 3.77 |
| point_pk_literal_text | sqlite-file | 100x200 | 4.19 | 4.75 | 5.58 | 7.30 |
| secondary_unique_lookup | trixdb-memory | 100x200 | 4.77 | 5.20 | 5.99 | 8.46 |
| secondary_unique_lookup | trixdb-file | 100x200 | 6.21 | 6.52 | 7.98 | 9.52 |
| secondary_unique_lookup | sqlite-memory | 100x200 | 1.00 | 1.08 | 1.34 | 1.60 |
| secondary_unique_lookup | sqlite-file | 100x200 | 2.89 | 3.21 | 3.52 | 3.91 |
| secondary_multi_lookup | trixdb-memory | 100x100 | 20.86 | 23.12 | 28.47 | 29.52 |
| secondary_multi_lookup | trixdb-file | 100x100 | 21.79 | 23.91 | 27.77 | 29.64 |
| secondary_multi_lookup | sqlite-memory | 100x100 | 3.00 | 3.60 | 4.62 | 5.16 |
| secondary_multi_lookup | sqlite-file | 100x100 | 5.02 | 5.77 | 7.71 | 8.33 |
| topk_range_filter | trixdb-memory | 100x10 | 68.72 | 72.85 | 99.56 | 130.69 |
| topk_range_filter | trixdb-file | 100x10 | 76.49 | 81.18 | 100.76 | 107.58 |
| topk_range_filter | sqlite-memory | 100x10 | 11.33 | 12.76 | 16.41 | 23.80 |
| topk_range_filter | sqlite-file | 100x10 | 13.53 | 15.31 | 19.50 | 22.03 |
| wide_projected_scan | trixdb-memory | 100x1 | 1726.20 | 1871.90 | 2273.00 | 2383.70 |
| wide_projected_scan | trixdb-file | 100x1 | 2230.00 | 2381.50 | 2866.10 | 3068.30 |
| wide_projected_scan | sqlite-memory | 100x1 | 368.20 | 431.30 | 532.00 | 618.80 |
| wide_projected_scan | sqlite-file | 100x1 | 355.70 | 431.80 | 518.10 | 827.40 |
| join_selective_topk | trixdb-memory | 100x1 | 378.00 | 416.70 | 525.90 | 584.80 |
| join_selective_topk | trixdb-file | 100x1 | 484.60 | 529.20 | 646.40 | 1031.70 |
| join_selective_topk | sqlite-memory | 100x1 | 86.00 | 109.10 | 168.20 | 295.30 |
| join_selective_topk | sqlite-file | 100x1 | 89.60 | 110.10 | 143.20 | 165.20 |
| join_10k_x_2k | trixdb-memory | 100x1 | 5761.30 | 6342.90 | 7215.20 | 7486.40 |
| join_10k_x_2k | trixdb-file | 100x1 | 6247.30 | 6857.60 | 7312.30 | 7964.30 |
| join_10k_x_2k | sqlite-memory | 100x1 | 2745.40 | 2986.50 | 3304.80 | 3680.20 |
| join_10k_x_2k | sqlite-file | 100x1 | 2798.20 | 3037.50 | 3634.20 | 3718.50 |
| report_leftjoin_groupby_having | trixdb-memory | 100x1 | 7852.20 | 9189.40 | 10935.80 | 11178.40 |
| report_leftjoin_groupby_having | trixdb-file | 100x1 | 8326.40 | 9896.70 | 11023.40 | 11679.50 |
| report_leftjoin_groupby_having | sqlite-memory | 100x1 | 2977.80 | 3191.30 | 3667.60 | 3922.70 |
| report_leftjoin_groupby_having | sqlite-file | 100x1 | 2924.20 | 3106.40 | 3701.00 | 4384.20 |
| exists_semijoin | trixdb-memory | 100x1 | 1622.90 | 1850.80 | 2181.30 | 2436.80 |
| exists_semijoin | trixdb-file | 100x1 | 2262.10 | 2493.60 | 2715.00 | 2970.80 |
| exists_semijoin | sqlite-memory | 100x1 | 1556.50 | 1674.10 | 2138.40 | 2439.20 |
| exists_semijoin | sqlite-file | 100x1 | 1559.90 | 1689.90 | 1948.00 | 2270.10 |
| window_row_number | trixdb-memory | 100x1 | 4388.10 | 4979.60 | 5878.20 | 6657.80 |
| window_row_number | trixdb-file | 100x1 | 4877.00 | 5451.00 | 6274.90 | 6806.60 |
| window_row_number | sqlite-memory | 100x1 | 5011.50 | 5516.10 | 6139.10 | 6870.80 |
| window_row_number | sqlite-file | 100x1 | 5102.80 | 5529.90 | 6160.20 | 6461.40 |
| window_top3_per_group | trixdb-memory | 100x1 | 4586.60 | 5177.60 | 6203.40 | 7469.30 |
| window_top3_per_group | trixdb-file | 100x1 | 5101.70 | 5725.90 | 6804.30 | 8239.20 |
| window_top3_per_group | sqlite-memory | 100x1 | 5115.50 | 5578.10 | 6477.60 | 7155.20 |
| window_top3_per_group | sqlite-file | 100x1 | 5115.30 | 5553.80 | 6540.40 | 6928.20 |
| insert_single | trixdb-memory | 100x10 | 11.58 | 16.88 | 31.38 | 60.70 |
| insert_single | trixdb-file | 100x10 | 1048.97 | 1239.68 | 1489.75 | 1685.33 |
| insert_single | sqlite-memory | 100x10 | 3.41 | 5.47 | 11.63 | 14.37 |
| insert_single | sqlite-file | 100x10 | 721.84 | 816.84 | 1042.00 | 1477.05 |
| insert_single_read_committed | trixdb-memory | 100x10 | 11.83 | 23.09 | 32.16 | 49.77 |
| insert_single_read_committed | trixdb-file | 100x10 | 991.77 | 1183.80 | 1391.98 | 1910.13 |
| insert_single_read_committed | sqlite-memory | 100x10 | 3.45 | 5.73 | 10.29 | 15.87 |
| insert_single_read_committed | sqlite-file | 100x10 | 708.29 | 785.29 | 1048.28 | 1579.10 |
| insert_batch_1000 | trixdb-memory | 100x1000 | 7.02 | 8.01 | 9.08 | 9.42 |
| insert_batch_1000 | trixdb-file | 100x1000 | 18.54 | 43.78 | 88.14 | 112.87 |
| insert_batch_1000 | sqlite-memory | 100x1000 | 0.98 | 1.38 | 1.76 | 1.89 |
| insert_batch_1000 | sqlite-file | 100x1000 | 2.39 | 6.32 | 24.23 | 26.37 |
| update_nonindexed | trixdb-memory | 100x10 | 9.25 | 19.13 | 41.42 | 65.90 |
| update_nonindexed | trixdb-file | 100x10 | 958.97 | 1541.07 | 4600.78 | 5363.14 |
| update_nonindexed | sqlite-memory | 100x10 | 2.52 | 4.11 | 8.47 | 17.21 |
| update_nonindexed | sqlite-file | 100x10 | 655.52 | 970.14 | 3150.31 | 4395.96 |
| update_indexed | trixdb-memory | 100x10 | 16.87 | 22.69 | 43.92 | 72.39 |
| update_indexed | trixdb-file | 100x10 | 1008.15 | 1216.24 | 2100.06 | 3024.20 |
| update_indexed | sqlite-memory | 100x10 | 3.92 | 5.29 | 10.54 | 20.11 |
| update_indexed | sqlite-file | 100x10 | 679.75 | 734.38 | 1535.44 | 1744.07 |
| delete_indexed_range | trixdb-memory | 100x2 | 136.10 | 180.45 | 252.25 | 310.70 |
| delete_indexed_range | trixdb-file | 100x2 | 2410.30 | 5446.20 | 7993.25 | 9774.05 |
| delete_indexed_range | sqlite-memory | 100x2 | 36.70 | 57.50 | 106.25 | 162.00 |
| delete_indexed_range | sqlite-file | 100x2 | 980.40 | 4544.45 | 9079.55 | 10890.80 |
| mixed_80_20_t1 | trixdb-memory | 40x400 | 4.71 | 5.43 | 9.77 | 10.21 |
| mixed_80_20_t1 | trixdb-file | 40x400 | 224.58 | 312.18 | 899.42 | 924.94 |
| mixed_80_20_t1 | sqlite-memory | 40x400 | 1.11 | 1.48 | 2.57 | 2.94 |
| mixed_80_20_t1 | sqlite-file | 40x400 | 156.03 | 216.95 | 526.03 | 669.44 |
| mixed_80_20_t4 | trixdb-memory | 40x400 | 3.70 | 5.34 | 7.48 | 8.61 |
| mixed_80_20_t4 | trixdb-file | 40x400 | 158.93 | 424.61 | 752.82 | 898.57 |
| mixed_80_20_t4 | sqlite-memory | 40x400 | 1.96 | 2.71 | 5.58 | 6.61 |
| mixed_80_20_t4 | sqlite-file | 40x400 | 266.41 | 556.65 | 1274.15 | 2036.34 |
| mixed_80_20_t8 | trixdb-memory | 40x400 | 4.42 | 5.80 | 7.37 | 8.73 |
| mixed_80_20_t8 | trixdb-file | 40x400 | 140.90 | 195.78 | 340.26 | 429.13 |
| mixed_80_20_t8 | sqlite-memory | 40x400 | 2.22 | 3.24 | 5.59 | 6.26 |
| mixed_80_20_t8 | sqlite-file | 40x400 | 365.14 | 516.61 | 1483.95 | 2005.98 |

## Failures and mismatches

None.

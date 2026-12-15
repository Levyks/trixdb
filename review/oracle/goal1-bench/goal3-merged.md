# TrixDB vs SQLite 3.54.1 (full run)

Ratio = trixdb time / sqlite time; above 1.00x means TrixDB is slower.

| workload | rows/op | mem p50 | mem min | file p50 | file min |
|---|---:|---:|---:|---:|---:|
| point_pk_prepared | 1.0 | 5.07x | 5.17x | 1.76x | 1.82x |
| point_pk_text | 1.0 | 5.04x | 5.34x | 1.53x | 1.71x |
| point_pk_literal_text | 1.0 | 8.11x | 8.28x | 4.64x | 4.87x |
| secondary_unique_lookup | 1.0 | 4.67x | 4.96x | 2.01x | 2.17x |
| secondary_multi_lookup | 5.6 | 6.70x | 7.26x | 4.11x | 4.54x |
| topk_range_filter | 25.0 | 5.75x | 6.14x | 5.42x | 5.82x |
| wide_projected_scan | 525.2 | 5.43x | 5.77x | 6.55x | 7.44x |
| join_selective_topk | 50.0 | 4.08x | 4.62x | 5.06x | 5.64x |
| join_10k_x_2k | 4340.0 | 2.21x | 2.15x | 2.30x | 2.29x |
| report_leftjoin_groupby_having | 4.0 | 2.99x | 2.70x | 3.22x | 2.92x |
| exists_semijoin | 742.8 | 1.23x | 1.16x | 1.55x | 1.57x |
| window_row_number | 4913.0 | 0.94x | 0.92x | 1.03x | 0.98x |
| window_top3_per_group | 3966.0 | 0.95x | 0.93x | 1.04x | 1.03x |
| insert_single | 1.0 | 3.32x | 3.58x | 1.51x | 1.46x |
| insert_single_read_committed | 1.0 | 2.90x | 3.51x | 1.49x | 1.43x |
| insert_batch_1000 | 1.0 | 7.05x | 8.57x | 7.58x | 7.02x |
| update_nonindexed | 1.0 | 4.65x | 4.24x | 1.38x | 1.33x |
| update_indexed | 1.0 | 4.49x | 4.75x | 1.64x | 1.48x |
| delete_indexed_range | 1.0 | 4.26x | 4.40x | 2.54x | 2.53x |
| mixed_80_20_t1 | 1.0 | 3.82x | 4.35x | 1.35x | 1.42x |
| mixed_80_20_t4 | 1.0 | 1.97x | 2.06x | 0.38x | 0.55x |
| mixed_80_20_t8 | 1.0 | 1.66x | 1.73x | 0.25x | 0.38x |

Microseconds per operation.

| workload | engine | samples x ops | min | p50 | p95 | p99 |
|---|---|---:|---:|---:|---:|---:|
| point_pk_prepared | trixdb-memory | 100x200 | 3.74 | 4.37 | 5.46 | 6.02 |
| point_pk_prepared | trixdb-file | 100x200 | 4.38 | 5.03 | 6.39 | 8.78 |
| point_pk_prepared | sqlite-memory | 100x200 | 0.72 | 0.86 | 1.06 | 1.16 |
| point_pk_prepared | sqlite-file | 100x200 | 2.41 | 2.85 | 3.68 | 3.87 |
| point_pk_text | trixdb-memory | 100x200 | 3.97 | 4.27 | 5.44 | 6.36 |
| point_pk_text | trixdb-file | 100x200 | 4.77 | 5.00 | 5.73 | 8.00 |
| point_pk_text | sqlite-memory | 100x200 | 0.74 | 0.85 | 1.24 | 1.93 |
| point_pk_text | sqlite-file | 100x200 | 2.80 | 3.26 | 4.17 | 4.87 |
| point_pk_literal_text | trixdb-memory | 100x200 | 20.31 | 22.85 | 27.98 | 31.29 |
| point_pk_literal_text | trixdb-file | 100x200 | 22.05 | 24.11 | 27.70 | 31.40 |
| point_pk_literal_text | sqlite-memory | 100x200 | 2.45 | 2.82 | 3.50 | 7.88 |
| point_pk_literal_text | sqlite-file | 100x200 | 4.52 | 5.20 | 6.63 | 7.63 |
| secondary_unique_lookup | trixdb-memory | 100x200 | 5.13 | 5.50 | 6.63 | 7.89 |
| secondary_unique_lookup | trixdb-file | 100x200 | 6.48 | 6.81 | 7.67 | 9.42 |
| secondary_unique_lookup | sqlite-memory | 100x200 | 1.03 | 1.18 | 1.54 | 1.98 |
| secondary_unique_lookup | sqlite-file | 100x200 | 2.99 | 3.39 | 4.35 | 5.21 |
| secondary_multi_lookup | trixdb-memory | 100x100 | 22.03 | 24.10 | 29.30 | 35.24 |
| secondary_multi_lookup | trixdb-file | 100x100 | 22.36 | 24.29 | 29.61 | 42.86 |
| secondary_multi_lookup | sqlite-memory | 100x100 | 3.03 | 3.60 | 4.41 | 6.45 |
| secondary_multi_lookup | sqlite-file | 100x100 | 4.92 | 5.92 | 7.45 | 9.58 |
| topk_range_filter | trixdb-memory | 100x10 | 68.82 | 74.02 | 90.08 | 106.22 |
| topk_range_filter | trixdb-file | 100x10 | 77.87 | 83.20 | 111.11 | 136.64 |
| topk_range_filter | sqlite-memory | 100x10 | 11.21 | 12.87 | 20.39 | 26.66 |
| topk_range_filter | sqlite-file | 100x10 | 13.37 | 15.34 | 24.96 | 47.20 |
| wide_projected_scan | trixdb-memory | 100x1 | 2279.70 | 2472.70 | 3119.80 | 3634.00 |
| wide_projected_scan | trixdb-file | 100x1 | 2795.70 | 3051.10 | 3398.60 | 4023.70 |
| wide_projected_scan | sqlite-memory | 100x1 | 395.30 | 455.40 | 521.70 | 637.00 |
| wide_projected_scan | sqlite-file | 100x1 | 375.70 | 465.90 | 567.30 | 743.90 |
| join_selective_topk | trixdb-memory | 100x1 | 412.60 | 470.10 | 607.00 | 706.10 |
| join_selective_topk | trixdb-file | 100x1 | 523.00 | 586.70 | 712.20 | 939.60 |
| join_selective_topk | sqlite-memory | 100x1 | 89.40 | 115.30 | 174.90 | 258.00 |
| join_selective_topk | sqlite-file | 100x1 | 92.80 | 116.00 | 151.40 | 168.50 |
| join_10k_x_2k | trixdb-memory | 100x1 | 5991.60 | 6599.00 | 7463.60 | 8993.10 |
| join_10k_x_2k | trixdb-file | 100x1 | 6446.90 | 6993.80 | 7813.70 | 8330.90 |
| join_10k_x_2k | sqlite-memory | 100x1 | 2785.10 | 2979.30 | 3404.90 | 3609.50 |
| join_10k_x_2k | sqlite-file | 100x1 | 2817.10 | 3046.00 | 3524.80 | 3646.30 |
| report_leftjoin_groupby_having | trixdb-memory | 100x1 | 8197.70 | 9778.80 | 11304.60 | 12272.00 |
| report_leftjoin_groupby_having | trixdb-file | 100x1 | 8761.80 | 10432.10 | 11836.70 | 12803.90 |
| report_leftjoin_groupby_having | sqlite-memory | 100x1 | 3039.50 | 3270.80 | 3736.80 | 4448.60 |
| report_leftjoin_groupby_having | sqlite-file | 100x1 | 3002.80 | 3240.50 | 3683.60 | 4215.80 |
| exists_semijoin | trixdb-memory | 100x1 | 1903.10 | 2427.20 | 2946.20 | 3316.80 |
| exists_semijoin | trixdb-file | 100x1 | 2454.30 | 3106.00 | 3968.90 | 4457.30 |
| exists_semijoin | sqlite-memory | 100x1 | 1634.70 | 1966.40 | 2485.00 | 2917.20 |
| exists_semijoin | sqlite-file | 100x1 | 1561.80 | 2003.50 | 2670.30 | 3046.20 |
| window_row_number | trixdb-memory | 100x1 | 4530.20 | 5058.70 | 6208.30 | 6462.10 |
| window_row_number | trixdb-file | 100x1 | 4903.30 | 5517.30 | 6326.80 | 7009.90 |
| window_row_number | sqlite-memory | 100x1 | 4903.80 | 5370.40 | 6310.80 | 6878.80 |
| window_row_number | sqlite-file | 100x1 | 5021.00 | 5353.10 | 6137.20 | 6916.40 |
| window_top3_per_group | trixdb-memory | 100x1 | 4821.40 | 5490.60 | 6386.90 | 6686.90 |
| window_top3_per_group | trixdb-file | 100x1 | 5291.00 | 6000.20 | 6894.20 | 8385.10 |
| window_top3_per_group | sqlite-memory | 100x1 | 5171.80 | 5791.50 | 6517.10 | 6991.30 |
| window_top3_per_group | sqlite-file | 100x1 | 5149.40 | 5774.30 | 6393.00 | 6806.70 |
| insert_single | trixdb-memory | 100x10 | 13.08 | 17.22 | 33.15 | 39.08 |
| insert_single | trixdb-file | 100x10 | 1019.59 | 1152.88 | 1389.03 | 1846.84 |
| insert_single | sqlite-memory | 100x10 | 3.65 | 5.18 | 10.51 | 23.00 |
| insert_single | sqlite-file | 100x10 | 696.48 | 763.01 | 871.32 | 1396.19 |
| insert_single_read_committed | trixdb-memory | 100x10 | 12.81 | 17.00 | 32.27 | 51.01 |
| insert_single_read_committed | trixdb-file | 100x10 | 1004.80 | 1151.57 | 1304.05 | 1354.36 |
| insert_single_read_committed | sqlite-memory | 100x10 | 3.65 | 5.87 | 9.28 | 11.28 |
| insert_single_read_committed | sqlite-file | 100x10 | 703.09 | 771.05 | 1071.97 | 2403.46 |
| insert_batch_1000 | trixdb-memory | 100x1000 | 7.71 | 9.43 | 10.84 | 11.39 |
| insert_batch_1000 | trixdb-file | 100x1000 | 17.73 | 56.07 | 93.28 | 125.33 |
| insert_batch_1000 | sqlite-memory | 100x1000 | 0.90 | 1.34 | 1.98 | 2.37 |
| insert_batch_1000 | sqlite-file | 100x1000 | 2.53 | 7.39 | 26.87 | 32.61 |
| update_nonindexed | trixdb-memory | 100x10 | 10.04 | 16.17 | 30.53 | 37.05 |
| update_nonindexed | trixdb-file | 100x10 | 872.78 | 1008.49 | 1162.26 | 1202.28 |
| update_nonindexed | sqlite-memory | 100x10 | 2.37 | 3.48 | 5.78 | 7.24 |
| update_nonindexed | sqlite-file | 100x10 | 657.56 | 731.82 | 834.97 | 1330.74 |
| update_indexed | trixdb-memory | 100x10 | 19.06 | 24.38 | 45.36 | 48.98 |
| update_indexed | trixdb-file | 100x10 | 992.64 | 1182.21 | 1654.48 | 1829.72 |
| update_indexed | sqlite-memory | 100x10 | 4.01 | 5.43 | 9.65 | 25.87 |
| update_indexed | sqlite-file | 100x10 | 672.71 | 719.24 | 878.93 | 1115.04 |
| delete_indexed_range | trixdb-memory | 100x2 | 174.55 | 216.35 | 358.10 | 412.30 |
| delete_indexed_range | trixdb-file | 100x2 | 2241.20 | 2616.05 | 3276.65 | 3742.25 |
| delete_indexed_range | sqlite-memory | 100x2 | 39.65 | 50.80 | 87.35 | 105.50 |
| delete_indexed_range | sqlite-file | 100x2 | 885.80 | 1030.30 | 2394.30 | 4328.40 |
| mixed_80_20_t1 | trixdb-memory | 40x400 | 4.88 | 5.47 | 6.97 | 8.87 |
| mixed_80_20_t1 | trixdb-file | 40x400 | 200.52 | 216.23 | 646.97 | 703.41 |
| mixed_80_20_t1 | sqlite-memory | 40x400 | 1.12 | 1.43 | 2.25 | 2.62 |
| mixed_80_20_t1 | sqlite-file | 40x400 | 141.59 | 160.51 | 503.70 | 1112.70 |
| mixed_80_20_t4 | trixdb-memory | 40x400 | 3.75 | 4.83 | 7.31 | 8.03 |
| mixed_80_20_t4 | trixdb-file | 40x400 | 133.20 | 177.78 | 517.67 | 674.61 |
| mixed_80_20_t4 | sqlite-memory | 40x400 | 1.83 | 2.45 | 3.88 | 4.62 |
| mixed_80_20_t4 | sqlite-file | 40x400 | 241.90 | 468.64 | 829.01 | 933.89 |
| mixed_80_20_t8 | trixdb-memory | 40x400 | 4.50 | 5.88 | 7.56 | 8.66 |
| mixed_80_20_t8 | trixdb-file | 40x400 | 120.54 | 183.86 | 498.12 | 795.80 |
| mixed_80_20_t8 | sqlite-memory | 40x400 | 2.60 | 3.54 | 6.35 | 8.03 |
| mixed_80_20_t8 | sqlite-file | 40x400 | 316.11 | 730.80 | 1460.49 | 2091.25 |

## Failures and mismatches

None.

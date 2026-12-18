# TrixDB vs SQLite 3.54.1 (full run)

Ratio = trixdb time / sqlite time; above 1.00x means TrixDB is slower.

| workload | rows/op | mem p50 | mem min | file p50 | file min |
|---|---:|---:|---:|---:|---:|
| point_pk_prepared | 1.0 | 6.56x | 6.78x | 1.93x | 1.93x |
| point_pk_text | 1.0 | 6.24x | 6.43x | 1.85x | 1.87x |
| point_pk_literal_text | 1.0 | 2.50x | 2.49x | 1.44x | 1.44x |
| secondary_unique_lookup | 1.0 | 5.39x | 5.43x | 2.16x | 2.18x |
| secondary_multi_lookup | 5.6 | 3.61x | 3.75x | 2.25x | 2.26x |
| topk_range_filter | 25.0 | 2.61x | 2.63x | 2.98x | 3.06x |
| wide_projected_scan | 525.2 | 5.53x | 5.91x | 6.91x | 7.50x |
| join_selective_topk | 50.0 | 3.77x | 4.34x | 4.90x | 5.63x |
| join_10k_x_2k | 4340.0 | 3.14x | 3.06x | 3.00x | 3.08x |
| report_leftjoin_groupby_having | 4.0 | 2.65x | 2.62x | 2.84x | 2.83x |
| exists_semijoin | 742.8 | 1.80x | 1.74x | 2.03x | 2.12x |
| window_row_number | 4913.0 | 1.02x | 0.93x | 1.05x | 0.99x |
| window_top3_per_group | 3966.0 | 1.03x | 0.96x | 1.09x | 1.05x |
| insert_single | 1.0 | 3.98x | 3.98x | 1.21x | 1.19x |
| insert_single_read_committed | 1.0 | 3.79x | 4.02x | 1.21x | 1.14x |
| insert_single_snapshot | 1.0 | 3.27x | 3.55x | 1.20x | 1.19x |
| insert_batch_1000 | 1.0 | 5.62x | 7.58x | 8.33x | 6.64x |
| update_nonindexed | 1.0 | 4.00x | 3.90x | 1.08x | 1.07x |
| update_indexed | 1.0 | 4.63x | 4.63x | 1.20x | 1.18x |
| delete_indexed_range | 1.0 | 4.88x | 4.44x | 2.45x | 2.68x |
| mixed_80_20_t1 | 1.0 | 3.96x | 4.71x | 1.18x | 1.17x |
| mixed_80_20_t4 | 1.0 | 1.23x | 1.20x | 0.41x | 0.41x |
| mixed_80_20_t8 | 1.0 | 1.06x | 1.05x | 0.22x | 0.25x |

Microseconds per operation.

| workload | engine | samples x ops | min | p50 | p95 | p99 |
|---|---|---:|---:|---:|---:|---:|
| point_pk_prepared | trixdb-memory | 100x200 | 3.96 | 4.11 | 4.56 | 5.56 |
| point_pk_prepared | trixdb-file | 100x200 | 4.54 | 4.66 | 4.98 | 6.51 |
| point_pk_prepared | sqlite-memory | 100x200 | 0.58 | 0.63 | 0.83 | 0.92 |
| point_pk_prepared | sqlite-file | 100x200 | 2.35 | 2.42 | 2.71 | 3.34 |
| point_pk_text | trixdb-memory | 100x200 | 3.76 | 3.88 | 4.04 | 4.16 |
| point_pk_text | trixdb-file | 100x200 | 4.33 | 4.44 | 4.58 | 4.63 |
| point_pk_text | sqlite-memory | 100x200 | 0.58 | 0.62 | 0.68 | 0.73 |
| point_pk_text | sqlite-file | 100x200 | 2.32 | 2.40 | 2.52 | 2.57 |
| point_pk_literal_text | trixdb-memory | 100x200 | 4.82 | 4.95 | 5.16 | 5.41 |
| point_pk_literal_text | trixdb-file | 100x200 | 5.38 | 5.49 | 5.70 | 5.86 |
| point_pk_literal_text | sqlite-memory | 100x200 | 1.93 | 1.98 | 2.08 | 2.20 |
| point_pk_literal_text | sqlite-file | 100x200 | 3.74 | 3.81 | 3.94 | 4.13 |
| secondary_unique_lookup | trixdb-memory | 100x200 | 4.66 | 4.76 | 5.00 | 5.14 |
| secondary_unique_lookup | trixdb-file | 100x200 | 5.80 | 5.88 | 6.02 | 6.16 |
| secondary_unique_lookup | sqlite-memory | 100x200 | 0.86 | 0.88 | 0.95 | 0.98 |
| secondary_unique_lookup | sqlite-file | 100x200 | 2.66 | 2.72 | 2.82 | 2.86 |
| secondary_multi_lookup | trixdb-memory | 100x100 | 8.56 | 9.54 | 10.86 | 11.49 |
| secondary_multi_lookup | trixdb-file | 100x100 | 9.32 | 9.95 | 10.70 | 10.96 |
| secondary_multi_lookup | sqlite-memory | 100x100 | 2.28 | 2.64 | 3.18 | 3.68 |
| secondary_multi_lookup | sqlite-file | 100x100 | 4.13 | 4.43 | 5.13 | 5.31 |
| topk_range_filter | trixdb-memory | 100x10 | 24.17 | 25.18 | 26.36 | 28.10 |
| topk_range_filter | trixdb-file | 100x10 | 32.90 | 34.08 | 35.79 | 37.15 |
| topk_range_filter | sqlite-memory | 100x10 | 9.18 | 9.64 | 10.14 | 11.81 |
| topk_range_filter | sqlite-file | 100x10 | 10.75 | 11.44 | 12.26 | 13.07 |
| wide_projected_scan | trixdb-memory | 100x1 | 1717.50 | 1914.50 | 2205.00 | 2256.30 |
| wide_projected_scan | trixdb-file | 100x1 | 2166.20 | 2297.10 | 2446.30 | 2504.30 |
| wide_projected_scan | sqlite-memory | 100x1 | 290.70 | 346.20 | 436.30 | 478.70 |
| wide_projected_scan | sqlite-file | 100x1 | 289.00 | 332.60 | 417.50 | 470.00 |
| join_selective_topk | trixdb-memory | 100x1 | 284.60 | 310.90 | 358.20 | 410.60 |
| join_selective_topk | trixdb-file | 100x1 | 392.60 | 414.80 | 457.60 | 480.20 |
| join_selective_topk | sqlite-memory | 100x1 | 65.60 | 82.40 | 103.70 | 109.60 |
| join_selective_topk | sqlite-file | 100x1 | 69.70 | 84.70 | 101.80 | 103.80 |
| join_10k_x_2k | trixdb-memory | 100x1 | 7057.80 | 7471.70 | 8271.10 | 9350.80 |
| join_10k_x_2k | trixdb-file | 100x1 | 7428.90 | 7677.90 | 8187.60 | 8823.10 |
| join_10k_x_2k | sqlite-memory | 100x1 | 2305.70 | 2380.70 | 2516.70 | 2656.40 |
| join_10k_x_2k | sqlite-file | 100x1 | 2410.50 | 2557.00 | 2732.60 | 2788.60 |
| report_leftjoin_groupby_having | trixdb-memory | 100x1 | 6479.80 | 6978.10 | 7589.20 | 7943.90 |
| report_leftjoin_groupby_having | trixdb-file | 100x1 | 6919.60 | 7267.70 | 7769.90 | 8047.80 |
| report_leftjoin_groupby_having | sqlite-memory | 100x1 | 2475.80 | 2633.20 | 2687.10 | 2702.10 |
| report_leftjoin_groupby_having | sqlite-file | 100x1 | 2443.00 | 2557.80 | 2696.00 | 2709.50 |
| exists_semijoin | trixdb-memory | 100x1 | 2245.90 | 2538.00 | 2874.20 | 2993.90 |
| exists_semijoin | trixdb-file | 100x1 | 2773.20 | 2886.40 | 3046.30 | 3184.10 |
| exists_semijoin | sqlite-memory | 100x1 | 1293.50 | 1407.30 | 1547.90 | 1565.90 |
| exists_semijoin | sqlite-file | 100x1 | 1306.80 | 1422.70 | 1573.90 | 1594.60 |
| window_row_number | trixdb-memory | 100x1 | 3886.40 | 4438.40 | 5376.40 | 5675.30 |
| window_row_number | trixdb-file | 100x1 | 4124.80 | 4588.60 | 5312.20 | 5796.90 |
| window_row_number | sqlite-memory | 100x1 | 4191.50 | 4360.20 | 4530.60 | 5102.00 |
| window_row_number | sqlite-file | 100x1 | 4169.20 | 4376.30 | 4497.40 | 4720.90 |
| window_top3_per_group | trixdb-memory | 100x1 | 4035.30 | 4500.20 | 5304.00 | 5820.90 |
| window_top3_per_group | trixdb-file | 100x1 | 4401.40 | 4778.30 | 5404.60 | 5552.60 |
| window_top3_per_group | sqlite-memory | 100x1 | 4221.70 | 4355.90 | 4472.10 | 4556.70 |
| window_top3_per_group | sqlite-file | 100x1 | 4181.90 | 4394.40 | 4569.10 | 5036.50 |
| insert_single | trixdb-memory | 100x10 | 14.63 | 23.97 | 30.33 | 31.03 |
| insert_single | trixdb-file | 100x10 | 991.40 | 1068.26 | 1350.39 | 1469.93 |
| insert_single | sqlite-memory | 100x10 | 3.68 | 6.03 | 8.99 | 9.91 |
| insert_single | sqlite-file | 100x10 | 831.90 | 884.94 | 966.23 | 1317.97 |
| insert_single_read_committed | trixdb-memory | 100x10 | 14.43 | 24.27 | 30.99 | 31.25 |
| insert_single_read_committed | trixdb-file | 100x10 | 952.45 | 1069.23 | 1166.11 | 1481.45 |
| insert_single_read_committed | sqlite-memory | 100x10 | 3.59 | 6.41 | 9.29 | 10.03 |
| insert_single_read_committed | sqlite-file | 100x10 | 834.77 | 880.18 | 930.60 | 1149.13 |
| insert_single_snapshot | trixdb-memory | 100x10 | 13.14 | 21.23 | 28.13 | 28.91 |
| insert_single_snapshot | trixdb-file | 100x10 | 989.73 | 1062.51 | 1321.63 | 1443.81 |
| insert_single_snapshot | sqlite-memory | 100x10 | 3.70 | 6.49 | 8.26 | 9.74 |
| insert_single_snapshot | sqlite-file | 100x10 | 830.48 | 884.93 | 971.32 | 1214.83 |
| insert_batch_1000 | trixdb-memory | 100x1000 | 6.78 | 7.98 | 9.00 | 9.68 |
| insert_batch_1000 | trixdb-file | 100x1000 | 12.68 | 26.86 | 34.48 | 37.14 |
| insert_batch_1000 | sqlite-memory | 100x1000 | 0.90 | 1.42 | 1.91 | 2.08 |
| insert_batch_1000 | sqlite-file | 100x1000 | 1.91 | 3.22 | 12.76 | 14.16 |
| update_nonindexed | trixdb-memory | 100x10 | 10.09 | 16.51 | 22.17 | 23.76 |
| update_nonindexed | trixdb-file | 100x10 | 1002.48 | 1073.25 | 1138.24 | 1242.58 |
| update_nonindexed | sqlite-memory | 100x10 | 2.59 | 4.13 | 5.05 | 5.81 |
| update_nonindexed | sqlite-file | 100x10 | 937.99 | 993.83 | 1048.64 | 1332.79 |
| update_indexed | trixdb-memory | 100x10 | 20.51 | 31.41 | 40.78 | 42.31 |
| update_indexed | trixdb-file | 100x10 | 985.88 | 1062.43 | 1378.35 | 1401.02 |
| update_indexed | sqlite-memory | 100x10 | 4.43 | 6.79 | 8.47 | 8.76 |
| update_indexed | sqlite-file | 100x10 | 832.39 | 886.37 | 993.50 | 1314.00 |
| delete_indexed_range | trixdb-memory | 100x2 | 178.80 | 279.80 | 346.95 | 359.55 |
| delete_indexed_range | trixdb-file | 100x2 | 2452.30 | 2827.45 | 3169.05 | 4442.15 |
| delete_indexed_range | sqlite-memory | 100x2 | 40.25 | 57.35 | 78.30 | 82.95 |
| delete_indexed_range | sqlite-file | 100x2 | 914.75 | 1154.25 | 2651.90 | 4420.05 |
| mixed_80_20_t1 | trixdb-memory | 40x400 | 6.13 | 6.90 | 7.92 | 8.18 |
| mixed_80_20_t1 | trixdb-file | 40x400 | 219.59 | 226.81 | 242.62 | 245.87 |
| mixed_80_20_t1 | sqlite-memory | 40x400 | 1.30 | 1.74 | 2.18 | 2.25 |
| mixed_80_20_t1 | sqlite-file | 40x400 | 187.83 | 191.90 | 203.32 | 208.44 |
| mixed_80_20_t4 | trixdb-memory | 40x400 | 3.19 | 3.89 | 4.60 | 4.84 |
| mixed_80_20_t4 | trixdb-file | 40x400 | 108.69 | 127.63 | 145.04 | 176.36 |
| mixed_80_20_t4 | sqlite-memory | 40x400 | 2.66 | 3.16 | 3.64 | 4.21 |
| mixed_80_20_t4 | sqlite-file | 40x400 | 262.61 | 309.51 | 325.63 | 331.70 |
| mixed_80_20_t8 | trixdb-memory | 40x400 | 3.33 | 4.03 | 4.80 | 5.01 |
| mixed_80_20_t8 | trixdb-file | 40x400 | 73.05 | 94.17 | 118.11 | 137.44 |
| mixed_80_20_t8 | sqlite-memory | 40x400 | 3.17 | 3.80 | 4.16 | 4.19 |
| mixed_80_20_t8 | sqlite-file | 40x400 | 286.62 | 424.66 | 433.92 | 438.78 |

## Failures and mismatches

None.

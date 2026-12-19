# Application mix against SQLite
From `sqlite_vs_trixdb` (bench/README.md): the same workloads on each engine, every result checksummed against an independent model. Per-operation p50 in microseconds; `trixdb/sqlite` is TrixDB p50 over SQLite p50 on the same backend (above 1 means TrixDB is slower). File backends are durable (redb immediate vs SQLite WAL FULL).

| workload | trixdb-memory p50 us | sqlite-memory p50 us | trixdb-file p50 us | sqlite-file p50 us | trixdb/sqlite memory | trixdb/sqlite file |
|---|---|---|---|---|---|---|
| point_pk_prepared | 2.2 | 0.6 | 2.8 | 2.4 | 3.80 | 1.18 |
| point_pk_text | 2.0 | 0.6 | 2.5 | 2.3 | 3.39 | 1.08 |
| point_pk_literal_text | 3.0 | 1.9 | 3.6 | 3.8 | 1.58 | 0.95 |
| secondary_unique_lookup | 2.6 | 0.9 | 3.8 | 2.7 | 3.01 | 1.38 |
| secondary_multi_lookup | 7.3 | 2.5 | 7.8 | 4.4 | 2.93 | 1.76 |
| topk_range_filter | 21.8 | 9.8 | 30.3 | 11.6 | 2.22 | 2.62 |
| wide_projected_scan | 1,933.9 | 333.1 | 2,316.2 | 327.7 | 5.81 | 7.07 |
| join_selective_topk | 342.6 | 89.6 | 431.3 | 91.3 | 3.82 | 4.72 |
| join_10k_x_2k | 7,638.4 | 2,363.3 | 7,787.5 | 2,414.5 | 3.23 | 3.23 |
| report_leftjoin_groupby_having | 14,345.3 | 2,684.5 | 14,893.8 | 2,658.3 | 5.34 | 5.60 |
| exists_semijoin | 2,647.7 | 1,394.8 | 2,931.6 | 1,404.0 | 1.90 | 2.09 |
| window_row_number | 4,302.2 | 4,325.1 | 4,748.5 | 4,342.3 | 0.99 | 1.09 |
| window_top3_per_group | 4,456.0 | 4,355.7 | 4,758.8 | 4,360.5 | 1.02 | 1.09 |
| insert_single | 23.9 | 6.4 | 1,067.8 | 885.2 | 3.74 | 1.21 |
| insert_single_read_committed | 24.0 | 5.9 | 1,080.0 | 885.1 | 4.10 | 1.22 |
| insert_single_snapshot | 21.2 | 6.3 | 1,056.4 | 883.3 | 3.36 | 1.20 |
| insert_batch_1000 | 8.1 | 1.4 | 27.6 | 3.4 | 5.70 | 8.15 |
| update_nonindexed | 16.5 | 3.8 | 1,077.4 | 999.0 | 4.37 | 1.08 |
| update_indexed | 30.3 | 7.3 | 1,066.8 | 888.8 | 4.18 | 1.20 |
| delete_indexed_range | 274.4 | 56.8 | 2,966.5 | 1,160.9 | 4.83 | 2.56 |
| mixed_80_20_t1 | 5.1 | 1.6 | 223.4 | 191.5 | 3.26 | 1.17 |
| mixed_80_20_t4 | 3.4 | 3.4 | 117.1 | 307.7 | 1.01 | 0.38 |
| mixed_80_20_t8 | 3.6 | 3.8 | 81.5 | 424.4 | 0.93 | 0.19 |

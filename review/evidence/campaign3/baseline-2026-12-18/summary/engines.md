# Application mix against SQLite
From `sqlite_vs_trixdb` (bench/README.md): the same workloads on each engine, every result checksummed against an independent model. Per-operation p50 in microseconds; `trixdb/sqlite` is TrixDB p50 over SQLite p50 on the same backend (above 1 means TrixDB is slower). File backends are durable (redb immediate vs SQLite WAL FULL).

| workload | trixdb-memory p50 us | sqlite-memory p50 us | trixdb-file p50 us | sqlite-file p50 us | trixdb/sqlite memory | trixdb/sqlite file |
|---|---|---|---|---|---|---|
| point_pk_prepared | 4.1 | 0.6 | 4.7 | 2.4 | 6.56 | 1.93 |
| point_pk_text | 3.9 | 0.6 | 4.4 | 2.4 | 6.24 | 1.85 |
| point_pk_literal_text | 5.0 | 2.0 | 5.5 | 3.8 | 2.50 | 1.44 |
| secondary_unique_lookup | 4.8 | 0.9 | 5.9 | 2.7 | 5.39 | 2.16 |
| secondary_multi_lookup | 9.5 | 2.6 | 9.9 | 4.4 | 3.61 | 2.25 |
| topk_range_filter | 25.2 | 9.6 | 34.1 | 11.4 | 2.61 | 2.98 |
| wide_projected_scan | 1,914.5 | 346.2 | 2,297.1 | 332.6 | 5.53 | 6.91 |
| join_selective_topk | 310.9 | 82.4 | 414.8 | 84.7 | 3.77 | 4.90 |
| join_10k_x_2k | 7,471.7 | 2,380.7 | 7,677.9 | 2,557.0 | 3.14 | 3.00 |
| report_leftjoin_groupby_having | 6,978.1 | 2,633.2 | 7,267.7 | 2,557.8 | 2.65 | 2.84 |
| exists_semijoin | 2,538.0 | 1,407.3 | 2,886.4 | 1,422.7 | 1.80 | 2.03 |
| window_row_number | 4,438.4 | 4,360.2 | 4,588.6 | 4,376.3 | 1.02 | 1.05 |
| window_top3_per_group | 4,500.2 | 4,355.9 | 4,778.3 | 4,394.4 | 1.03 | 1.09 |
| insert_single | 24.0 | 6.0 | 1,068.3 | 884.9 | 3.98 | 1.21 |
| insert_single_read_committed | 24.3 | 6.4 | 1,069.2 | 880.2 | 3.79 | 1.21 |
| insert_single_snapshot | 21.2 | 6.5 | 1,062.5 | 884.9 | 3.27 | 1.20 |
| insert_batch_1000 | 8.0 | 1.4 | 26.9 | 3.2 | 5.62 | 8.33 |
| update_nonindexed | 16.5 | 4.1 | 1,073.2 | 993.8 | 4.00 | 1.08 |
| update_indexed | 31.4 | 6.8 | 1,062.4 | 886.4 | 4.63 | 1.20 |
| delete_indexed_range | 279.8 | 57.4 | 2,827.4 | 1,154.2 | 4.88 | 2.45 |
| mixed_80_20_t1 | 6.9 | 1.7 | 226.8 | 191.9 | 3.96 | 1.18 |
| mixed_80_20_t4 | 3.9 | 3.2 | 127.6 | 309.5 | 1.23 | 0.41 |
| mixed_80_20_t8 | 4.0 | 3.8 | 94.2 | 424.7 | 1.06 | 0.22 |

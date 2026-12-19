# Query patterns: round1-2026-12-18 against baseline-2026-12-18

p50 latency in microseconds and allocations per execution, prepared statements. `speedup` is before over after (above 1 is faster). Patterns that errored in either run are marked.

## memory

| dialect | pattern | before us | after us | speedup | allocs before | allocs after |
|---|---|---|---|---|---|---|
| mysql | count_star | 931.9 | 636.9 | 1.46 | 9,508 | 84 |
| mysql | delete_insert_commit | 18.9 | 18.6 | 1.02 | 237 | 237 |
| mysql | distinct_region | 11,784 | 3,120 | 3.78 | 172,907 | 40,687 |
| mysql | exists_correlated | 1,146 | 495.6 | 2.31 | 11,700 | 2,589 |
| mysql | group_by_status | 38,792 | 22,575 | 1.72 | 490,055 | 200,232 |
| mysql | in_list_10 | 2,401 | 21.3 | 112.72 | 21,872 | 465 |
| mysql | index_order_limit | 106.5 | 34.5 | 3.09 | 1,539 | 423 |
| mysql | insert_100_commit | 1,625 | 1,613 | 1.01 | 28,935 | 28,935 |
| mysql | insert_commit | 12.3 | 12.5 | 0.98 | 155 | 155 |
| mysql | join_group_region | 116,608 | 95,584 | 1.22 | 1,502,955 | 937,949 |
| mysql | join_pk_2 | 128.2 | 20.9 | 6.13 | 1,753 | 235 |
| mysql | join_range_100 | 326.6 | 104.8 | 3.12 | 3,712 | 800 |
| mysql | left_join_3 | 42,881 | 37.0 | 1158.94 | 410,155 | 487 |
| mysql | lob_read_100k | 185.0 | 18.2 | 10.16 | 289 | 56 |
| mysql | lob_write_100k | 375.1 | 47.1 | 7.96 | 1,742 | 139 |
| mysql | pk_miss | 42.2 | 3.80 | 11.11 | 725 | 53 |
| mysql | pk_point | 44.0 | 4.70 | 9.36 | 550 | 60 |
| mysql | pk_range_100 | 161.3 | 40.4 | 3.99 | 2,340 | 343 |
| mysql | scalar_subquery | 51,957 | 226.5 | 229.39 | 3,220 | 2,528 |
| mysql | scan_filter | 5,297 | 2,848 | 1.86 | 38,103 | 130 |
| mysql | secondary_eq | 63.8 | 10.9 | 5.85 | 867 | 89 |
| mysql | top_n_sort | 9,936 | 9,086 | 1.09 | 2,176 | 2,136 |
| mysql | update_index_range_commit | 65.2 | 59.2 | 1.10 | 605 | 547 |
| mysql | update_pk_commit | 10.7 | 11.2 | 0.96 | 135 | 135 |
| mysql | upsert_commit | 10.0 | 9.90 | 1.01 | 124 | 124 |
| mysql | window_row_number | 227.3 | 148.8 | 1.53 | 2,285 | 1,219 |
| oracle | count_star | 688.4 | 828.3 | 0.83 | 84 | 82 |
| oracle | delete_insert_commit | 26.9 | 17.6 | 1.53 | 376 | 199 |
| oracle | distinct_region | 3,011 | 3,020 | 1.00 | 40,998 | 40,981 |
| oracle | exists_correlated | 881.4 | 507.9 | 1.74 | 11,233 | 2,564 |
| oracle | group_by_status | 18,302 | 19,689 | 0.93 | 247,756 | 200,207 |
| oracle | in_list_10 | 2,310 | 26.0 | 88.85 | 289 | 333 |
| oracle | index_order_limit | 35.5 | 31.3 | 1.13 | 505 | 425 |
| oracle | insert_100_commit | 1,584 | 980.7 | 1.62 | 20,222 | 10,589 |
| oracle | insert_commit | 19.2 | 12.0 | 1.60 | 359 | 136 |
| oracle | join_group_region | 161,569 | 112,536 | 1.44 | 1,695,218 | 937,915 |
| oracle | join_pk_2 | 23.2 | 23.6 | 0.98 | 291 | 258 |
| oracle | join_range_100 | 165.0 | 132.7 | 1.24 | 1,531 | 831 |
| oracle | left_join_3 | 71,040 | 46.4 | 1531.04 | 453,457 | 521 |
| oracle | lob_read_100k | 165.9 | 16.7 | 9.93 | 1,569 | 36 |
| oracle | lob_write_100k | 190.6 | 44.7 | 4.26 | 1,728 | 122 |
| oracle | pk_miss | 4.60 | 2.60 | 1.77 | 74 | 33 |
| oracle | pk_point | 6.20 | 3.40 | 1.82 | 92 | 40 |
| oracle | pk_range_100 | 76.2 | 45.2 | 1.69 | 1,013 | 413 |
| oracle | scalar_subquery | 432.5 | 261.8 | 1.65 | 5,795 | 2,845 |
| oracle | scan_filter | 6,617 | 7,461 | 0.89 | 148 | 144 |
| oracle | secondary_eq | 14.5 | 9.10 | 1.59 | 143 | 68 |
| oracle | top_n_sort | 10,343 | 10,929 | 0.95 | 30,571 | 2,587 |
| oracle | update_index_range_commit | 89.2 | 66.8 | 1.34 | 1,093 | 519 |
| oracle | update_pk_commit | 16.2 | 10.0 | 1.62 | 226 | 119 |
| oracle | upsert_commit | 770.0 | 19.4 | 39.69 | 9,874 | 266 |
| oracle | window_row_number | 338.5 | 183.2 | 1.85 | 4,261 | 1,243 |

## file

| dialect | pattern | before us | after us | speedup | allocs before | allocs after |
|---|---|---|---|---|---|---|
| mysql | count_star | 2,622 | 2,648 | 0.99 | 2,141 | 2,139 |
| mysql | delete_insert_commit | 833.8 | 834.8 | 1.00 | 417 | 419 |
| mysql | distinct_region | 6,836 | 3,632 | 1.88 | 104,166 | 41,301 |
| mysql | exists_correlated | 1,682 | 707.9 | 2.38 | 24,415 | 3,890 |
| mysql | group_by_status | 55,273 | 24,263 | 2.28 | 882,410 | 202,287 |
| mysql | in_list_10 | 2,674 | 24.6 | 108.70 | 927 | 486 |
| mysql | index_order_limit | 72.2 | 42.8 | 1.69 | 885 | 468 |
| mysql | insert_100_commit | 3,987 | 4,059 | 0.98 | 30,096 | 30,096 |
| mysql | insert_commit | 1,064 | 1,055 | 1.01 | 298 | 299 |
| mysql | join_group_region | 118,484 | 102,285 | 1.16 | 1,361,288 | 1,047,469 |
| mysql | join_pk_2 | 72.2 | 21.3 | 3.39 | 1,119 | 258 |
| mysql | join_range_100 | 298.8 | 121.1 | 2.47 | 4,546 | 931 |
| mysql | left_join_3 | 42,694 | 45.6 | 936.28 | 391,995 | 538 |
| mysql | lob_read_100k | 166.8 | 20.1 | 8.30 | 301 | 68 |
| mysql | lob_write_100k | 1,555 | 1,315 | 1.18 | 296 | 296 |
| mysql | pk_miss | 23.4 | 4.70 | 4.98 | 382 | 65 |
| mysql | pk_point | 26.0 | 5.40 | 4.81 | 401 | 72 |
| mysql | pk_range_100 | 101.7 | 45.2 | 2.25 | 1,317 | 375 |
| mysql | scalar_subquery | 85,076 | 248.2 | 342.77 | 44,123 | 2,770 |
| mysql | scan_filter | 5,918 | 4,914 | 1.20 | 34,612 | 2,185 |
| mysql | secondary_eq | 42.8 | 13.5 | 3.17 | 511 | 113 |
| mysql | top_n_sort | 11,127 | 10,877 | 1.02 | 99,676 | 5,348 |
| mysql | update_index_range_commit | 1,298 | 1,265 | 1.03 | 883 | 817 |
| mysql | update_pk_commit | 865.8 | 869.9 | 1.00 | 272 | 272 |
| mysql | upsert_commit | 950.8 | 951.5 | 1.00 | 280 | 278 |
| mysql | window_row_number | 303.9 | 150.5 | 2.02 | 4,655 | 1,348 |
| oracle | count_star | 2,724 | 2,607 | 1.04 | 17,493 | 2,110 |
| oracle | delete_insert_commit | 1,068 | 1,072 | 1.00 | 338 | 338 |
| oracle | distinct_region | 3,403 | 3,465 | 0.98 | 41,604 | 41,587 |
| oracle | exists_correlated | 817.0 | 687.6 | 1.19 | 6,399 | 3,860 |
| oracle | group_by_status | 25,141 | 19,112 | 1.32 | 373,038 | 202,235 |
| oracle | in_list_10 | 2,638 | 27.4 | 96.27 | 698 | 352 |
| oracle | index_order_limit | 43.4 | 39.5 | 1.10 | 548 | 468 |
| oracle | insert_100_commit | 3,775 | 3,787 | 1.00 | 11,734 | 11,734 |
| oracle | insert_commit | 1,072 | 1,074 | 1.00 | 266 | 266 |
| oracle | join_group_region | 105,473 | 106,808 | 0.99 | 1,047,643 | 1,047,595 |
| oracle | join_pk_2 | 23.6 | 23.4 | 1.01 | 312 | 279 |
| oracle | join_range_100 | 243.3 | 137.8 | 1.77 | 3,458 | 959 |
| oracle | left_join_3 | 93,898 | 50.4 | 1863.06 | 1,163,391 | 570 |
| oracle | lob_read_100k | 140.9 | 17.7 | 7.96 | 90 | 46 |
| oracle | lob_write_100k | 1,249 | 1,238 | 1.01 | 239 | 239 |
| oracle | pk_miss | 5.30 | 3.30 | 1.61 | 84 | 43 |
| oracle | pk_point | 6.60 | 3.90 | 1.69 | 102 | 50 |
| oracle | pk_range_100 | 78.7 | 46.7 | 1.69 | 1,042 | 442 |
| oracle | scalar_subquery | 264.4 | 255.0 | 1.04 | 3,165 | 3,085 |
| oracle | scan_filter | 8,007 | 7,548 | 1.06 | 76,155 | 2,172 |
| oracle | secondary_eq | 13.4 | 9.80 | 1.37 | 163 | 88 |
| oracle | top_n_sort | 11,786 | 11,262 | 1.05 | 107,118 | 5,785 |
| oracle | update_index_range_commit | 1,705 | 1,698 | 1.00 | 760 | 760 |
| oracle | update_pk_commit | 1,063 | 1,064 | 1.00 | 235 | 235 |
| oracle | upsert_commit | 1,652 | 1,081 | 1.53 | 5,366 | 382 |
| oracle | window_row_number | 249.9 | 172.7 | 1.45 | 3,428 | 1,370 |

# Layer grid
Each workload is the same logical work measured at each engine layer (Redb, OrderedKv, Transaction, RowStore, Physical, Session, Wire). Latency in microseconds per operation; allocations per operation. Grid runs use 200 ops/thread, so p99 is indicative only. Instrumented rows carry probe overhead.

## layers/layers-file-grid.json

| layer | workload | variant | thr | ops | p50 us | p99 us | ops/s | allocs/op | KiB/op | peak KiB |
|---|---|---|---|---|---|---|---|---|---|---|
| Redb | pk_read | close | 1 | 200 | 0.7 | 1.1 | 1,176,471 | 2 | 0.2 | 2 |
| Redb | pk_read | end_to_end | 1 | 200 | 0.9 | 1.0 | 1,042,753 | 10 | 0.2 | 2 |
| OrderedKv | pk_read | close | 1 | 200 | 0.9 | 1.5 | 950,570 | 3 | 0.2 | 2 |
| OrderedKv | pk_read | end_to_end | 1 | 200 | 1.8 | 2.1 | 601,685 | 14 | 4.2 | 4 |
| Transaction | pk_read | close | 1 | 200 | 0.5 | 0.6 | 1,904,762 | 3 | 0.2 | 2 |
| Transaction | pk_read | end_to_end | 1 | 200 | 1.2 | 1.3 | 809,061 | 14 | 4.2 | 4 |
| RowStore | pk_read | close | 1 | 200 | 1.2 | 1.4 | 799,361 | 12 | 1.1 | 2 |
| RowStore | pk_read | end_to_end | 1 | 200 | 2.1 | 3.9 | 428,449 | 25 | 5.2 | 4 |
| Physical | pk_read | close | 1 | 200 | 22.3 | 26.9 | 44,385 | 279 | 19.4 | 10 |
| Physical | pk_read | end_to_end | 1 | 200 | 50.0 | 60.0 | 19,661 | 397 | 51.8 | 27 |
| Session | pk_read | close | 1 | 200 | 3.6 | 4.3 | 267,989 | 42 | 5.1 | 4 |
| Session | pk_read | end_to_end | 1 | 200 | 2.6 | 4.7 | 356,570 | 33 | 5.0 | 4 |
| Wire | pk_read | close | 1 | 200 | 238.5 | 348.2 | 4,061 | 928 | 132.6 | 48 |
| Wire | pk_read | end_to_end | 1 | 200 | 8,018.2 | 8,981.9 | 125 | 1,533 | 318.7 | 111 |
| RowStore | scan_w12_p3_s10 | close | 1 | 40 | 5,131.7 | 6,132.2 | 190 | 43,748 | 10,094.8 | 5,589 |
| Physical | scan_w12_p3_s10 | close | 1 | 40 | 1,845.8 | 1,896.4 | 531 | 4,854 | 576.0 | 339 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 1,847.7 | 1,889.5 | 532 | 5,455 | 733.8 | 374 |
| Wire | scan_w12_p3_s10 | close | 1 | 40 | 4,876.9 | 5,632.6 | 201 | 29,376 | 2,506.9 | 495 |
| RowStore | scan_w12_p2_s10 | close | 1 | 40 | 4,285.6 | 4,609.6 | 230 | 31,732 | 9,994.2 | 5,531 |
| Physical | scan_w12_p2_s10 | close | 1 | 40 | 1,763.5 | 1,872.4 | 555 | 2,834 | 531.9 | 301 |
| Session | scan_w12_p2_s10 | close | 1 | 40 | 1,759.4 | 2,256.4 | 559 | 3,436 | 690.5 | 368 |
| Wire | scan_w12_p2_s10 | close | 1 | 40 | 4,450.0 | 4,890.2 | 222 | 22,171 | 2,170.7 | 438 |
| RowStore | scan_w64_p3_s10 | close | 1 | 40 | 11,211.0 | 12,017.6 | 88 | 41,068 | 31,821.2 | 21,782 |
| Physical | scan_w64_p3_s10 | close | 1 | 40 | 4,415.9 | 4,959.2 | 224 | 14,001 | 2,734.8 | 1,175 |
| Session | scan_w64_p3_s10 | close | 1 | 40 | 4,672.5 | 5,192.2 | 213 | 12,987 | 2,812.6 | 1,210 |
| Wire | scan_w64_p3_s10 | close | 1 | 40 | 8,607.4 | 10,409.2 | 115 | 39,037 | 4,781.2 | 1,364 |
| RowStore | scan_w12_p12_s10 | close | 1 | 40 | 5,950.9 | 6,339.6 | 165 | 67,780 | 10,516.8 | 5,704 |
| Physical | scan_w12_p12_s10 | close | 1 | 40 | 2,134.7 | 2,713.5 | 450 | 8,926 | 890.7 | 636 |
| Session | scan_w12_p12_s10 | close | 1 | 40 | 2,129.5 | 2,236.1 | 453 | 9,520 | 1,295.2 | 839 |
| Wire | scan_w12_p12_s10 | close | 1 | 40 | 8,472.8 | 10,197.0 | 117 | 95,377 | 7,058.4 | 1,193 |
| RowStore | scan_w64_p64_s10 | close | 1 | 40 | 28,312.2 | 29,678.9 | 35 | 293,404 | 35,195.5 | 24,384 |
| Physical | scan_w64_p64_s10 | close | 1 | 40 | 7,373.5 | 7,954.1 | 128 | 56,497 | 4,955.8 | 3,231 |
| Session | scan_w64_p64_s10 | close | 1 | 40 | 7,517.0 | 8,391.9 | 125 | 55,520 | 6,883.6 | 4,323 |
| Wire | scan_w64_p64_s10 | close | 1 | 40 | 34,233.8 | 36,779.6 | 29 | 482,839 | 35,733.6 | 5,936 |
| RowStore | scan_w12_p3_s0 | close | 1 | 40 | 4,010.9 | 5,069.4 | 242 | 40,715 | 9,940.8 | 5,589 |
| Physical | scan_w12_p3_s0 | close | 1 | 40 | 1,537.4 | 1,564.7 | 649 | 1,246 | 94.0 | 18 |
| Session | scan_w12_p3_s0 | close | 1 | 40 | 1,490.3 | 1,915.6 | 663 | 831 | 78.0 | 10 |
| Wire | scan_w12_p3_s0 | close | 1 | 40 | 1,977.1 | 2,421.8 | 500 | 1,178 | 161.9 | 28 |
| RowStore | scan_w12_p3_s1 | close | 1 | 40 | 3,861.3 | 4,843.0 | 253 | 41,051 | 9,958.3 | 5,589 |
| Physical | scan_w12_p3_s1 | close | 1 | 40 | 1,573.9 | 1,621.5 | 632 | 1,738 | 195.9 | 73 |
| Session | scan_w12_p3_s1 | close | 1 | 40 | 1,538.4 | 1,585.2 | 647 | 1,438 | 199.4 | 80 |
| Wire | scan_w12_p3_s1 | close | 1 | 40 | 2,354.5 | 4,053.6 | 408 | 4,665 | 481.7 | 171 |
| RowStore | scan_w12_p3_s10 | close | 1 | 40 | 3,948.9 | 4,599.2 | 246 | 43,748 | 10,094.8 | 5,589 |
| Physical | scan_w12_p3_s10 | close | 1 | 40 | 1,854.2 | 1,911.4 | 529 | 4,854 | 576.0 | 339 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 1,857.4 | 1,910.2 | 530 | 5,455 | 733.8 | 374 |
| Wire | scan_w12_p3_s10 | close | 1 | 40 | 5,033.6 | 7,313.1 | 190 | 29,376 | 2,506.9 | 495 |
| RowStore | scan_w12_p3_s50 | close | 1 | 40 | 4,571.6 | 5,491.2 | 208 | 55,922 | 10,857.8 | 5,589 |
| Physical | scan_w12_p3_s50 | close | 1 | 40 | 2,866.7 | 3,024.4 | 330 | 17,199 | 1,363.2 | 911 |
| Session | scan_w12_p3_s50 | close | 1 | 40 | 3,067.1 | 3,187.0 | 310 | 21,860 | 2,364.1 | 1,550 |
| Wire | scan_w12_p3_s50 | close | 1 | 40 | 16,328.8 | 17,651.4 | 60 | 139,273 | 10,725.4 | 1,113 |
| RowStore | scan_w12_p3_s100 | close | 1 | 40 | 4,957.4 | 6,363.0 | 186 | 70,728 | 11,761.3 | 6,200 |
| Physical | scan_w12_p3_s100 | close | 1 | 40 | 4,103.3 | 4,247.5 | 226 | 32,214 | 2,296.0 | 1,594 |
| Session | scan_w12_p3_s100 | close | 1 | 40 | 4,645.5 | 5,535.8 | 198 | 41,811 | 4,297.7 | 3,070 |
| Wire | scan_w12_p3_s100 | close | 1 | 40 | 30,134.9 | 33,115.4 | 32 | 272,978 | 20,686.0 | 1,781 |
| RowStore | scan_g07_num_c_signed | close | 1 | 40 | 3,196.0 | 3,711.1 | 300 | 35,690 | 9,790.7 | 4,906 |
| Physical | scan_g07_num_c_signed | close | 1 | 40 | 2,232.4 | 2,313.9 | 435 | 6,894 | 929.7 | 529 |
| Session | scan_g07_num_c_signed | close | 1 | 40 | 2,400.3 | 2,484.7 | 405 | 11,515 | 1,920.8 | 1,159 |
| Session | scan_g07_numu_c_unsigned | close | 1 | 40 | 1,692.9 | 1,736.2 | 480 | 16,409 | 1,773.8 | 1,162 |
| RowStore | scan_g07_num_c_dec_int | close | 1 | 40 | 3,195.1 | 3,701.1 | 301 | 35,690 | 9,790.7 | 4,906 |
| Physical | scan_g07_num_c_dec_int | close | 1 | 40 | 2,206.5 | 2,513.7 | 438 | 6,894 | 929.7 | 529 |
| Session | scan_g07_num_c_dec_int | close | 1 | 40 | 2,440.4 | 2,858.4 | 392 | 11,515 | 1,920.8 | 1,159 |
| RowStore | scan_g07_num_c_dec_frac | close | 1 | 40 | 4,495.3 | 5,289.4 | 182 | 54,703 | 9,977.3 | 4,906 |
| Physical | scan_g07_num_c_dec_frac | close | 1 | 40 | 2,506.0 | 2,685.1 | 284 | 25,907 | 1,116.3 | 529 |
| Session | scan_g07_num_c_dec_frac | close | 1 | 40 | 2,830.6 | 2,965.5 | 260 | 30,528 | 2,107.3 | 1,159 |
| RowStore | scan_g07_num_c_text | close | 1 | 40 | 3,883.6 | 4,915.1 | 243 | 55,616 | 9,965.8 | 4,994 |
| Physical | scan_g07_num_c_text | close | 1 | 40 | 2,514.6 | 2,603.9 | 376 | 16,820 | 1,017.0 | 573 |
| Session | scan_g07_num_c_text | close | 1 | 40 | 2,821.3 | 3,029.1 | 337 | 21,441 | 2,008.0 | 1,247 |
| RowStore | scan_g07_num_c_time | close | 1 | 40 | 3,246.9 | 4,037.0 | 294 | 35,690 | 9,790.7 | 4,906 |
| Physical | scan_g07_num_c_time | close | 1 | 40 | 2,207.4 | 2,713.7 | 436 | 6,894 | 929.7 | 529 |
| Session | scan_g07_num_c_time | close | 1 | 40 | 2,422.7 | 3,117.9 | 399 | 11,515 | 1,920.8 | 1,159 |
| RowStore | scan_g07_num_c_w16+c_w32+c_signed | close | 1 | 40 | 3,403.7 | 3,830.3 | 281 | 35,690 | 10,101.0 | 4,906 |
| Physical | scan_g07_num_c_w16+c_w32+c_signed | close | 1 | 40 | 2,409.8 | 2,640.8 | 398 | 6,900 | 1,241.5 | 840 |
| Session | scan_g07_num_c_w16+c_w32+c_signed | close | 1 | 40 | 2,700.1 | 2,827.4 | 357 | 11,521 | 2,231.5 | 1,470 |
| Redb | write_chain | close | 1 | 200 | 859.5 | 1,114.5 | 1,096 | 96 | 72.7 | 110 |
| OrderedKv | write_chain | close | 1 | 200 | 858.9 | 1,235.1 | 1,018 | 104 | 73.8 | 106 |
| Transaction | write_chain | close | 1 | 200 | 962.6 | 7,976.3 | 898 | 155 | 82.4 | 109 |
| RowStore | write_chain | close | 1 | 200 | 963.2 | 1,219.0 | 1,033 | 198 | 82.1 | 122 |
| Session | write_chain | close | 1 | 200 | 973.8 | 1,649.8 | 967 | 265 | 85.6 | 122 |
| Session | write_chain | end_to_end | 1 | 200 | 963.9 | 1,209.1 | 1,011 | 287 | 88.2 | 122 |
| Wire | write_chain | close | 1 | 200 | 1,312.6 | 1,594.0 | 748 | 1,191 | 232.4 | 143 |
| Wire | write_chain | end_to_end | 1 | 200 | 9,179.1 | 10,064.8 | 109 | 1,855 | 429.5 | 202 |
| Redb | write_chain | close | 1 | 200 | 1,450.7 | 1,873.6 | 697 | 158 | 282.5 | 1,886 |
| OrderedKv | write_chain | close | 1 | 200 | 1,458.7 | 1,851.5 | 700 | 222 | 292.6 | 1,893 |
| Transaction | write_chain | close | 1 | 200 | 1,469.9 | 2,162.4 | 655 | 520 | 324.1 | 1,907 |
| RowStore | write_chain | close | 1 | 200 | 1,572.6 | 2,029.5 | 631 | 854 | 334.7 | 1,832 |
| Session | write_chain | close | 1 | 200 | 1,678.8 | 2,269.1 | 587 | 1,130 | 355.3 | 1,831 |
| Session | write_chain | end_to_end | 1 | 200 | 1,727.9 | 2,595.5 | 551 | 1,828 | 430.7 | 1,832 |
| Wire | write_chain | close | 1 | 200 | 3,904.9 | 4,907.5 | 254 | 9,542 | 1,606.6 | 1,839 |
| Wire | write_chain | end_to_end | 1 | 200 | 11,815.9 | 12,991.1 | 85 | 10,209 | 1,805.3 | 1,915 |
| Redb | write_chain | close | 1 | 200 | 3,278.2 | 7,449.8 | 290 | 462 | 1,261.3 | 5,570 |
| OrderedKv | write_chain | close | 1 | 200 | 3,293.3 | 7,328.6 | 292 | 1,069 | 1,301.0 | 5,661 |
| Transaction | write_chain | close | 1 | 200 | 3,713.3 | 8,140.8 | 263 | 3,772 | 1,543.4 | 5,786 |
| RowStore | write_chain | close | 1 | 200 | 4,337.8 | 8,767.0 | 223 | 7,056 | 1,706.3 | 5,730 |
| Session | write_chain | close | 1 | 200 | 4,929.6 | 8,491.1 | 202 | 9,321 | 1,867.1 | 5,743 |
| Session | write_chain | end_to_end | 1 | 200 | 5,544.0 | 8,927.8 | 178 | 16,853 | 2,693.4 | 5,749 |
| Wire | write_chain | close | 1 | 200 | 24,095.5 | 28,027.0 | 41 | 92,657 | 14,174.0 | 5,749 |
| Wire | write_chain | end_to_end | 1 | 200 | 29,828.6 | 34,310.5 | 33 | 93,330 | 14,385.4 | 5,838 |
| Session | write_variant | close | 1 | 200 | 1,222.3 | 2,004.7 | 765 | 2,093 | 422.2 | 3,185 |
| Session | write_variant | close | 1 | 200 | 7,478.7 | 11,973.6 | 131 | 5,186 | 2,716.8 | 6,437 |
| Session | write_variant | close | 1 | 200 | 24,213.2 | 33,615.1 | 41 | 14,466 | 9,611.0 | 17,661 |
| Session | write_variant | close | 1 | 200 | 2,742.2 | 3,414.0 | 360 | 7,866 | 1,054.2 | 6,047 |
| Session | write_variant | close | 1 | 200 | 1,512.4 | 2,555.7 | 639 | 4,829 | 561.2 | 3,201 |
| Session | write_variant | close | 1 | 200 | 1,226.1 | 2,095.8 | 743 | 2,092 | 418.8 | 3,186 |
| Session | write_variant | close | 1 | 200 | 2,915.7 | 4,070.4 | 328 | 28,871 | 2,230.1 | 3,195 |
| Session | partition_scan_p1_touch1 | close | 1 | 40 | 40.5 | 47.6 | 23,546 | 535 | 74.8 | 37 |
| Session | partition_scan_p10_touch1 | close | 1 | 40 | 20.5 | 44.9 | 44,613 | 332 | 38.9 | 9 |
| Session | partition_scan_p10_touch2 | close | 1 | 40 | 25.7 | 33.0 | 37,854 | 379 | 45.3 | 13 |
| Session | partition_scan_p10_touchmany | close | 1 | 40 | 48.5 | 56.2 | 19,826 | 631 | 71.0 | 27 |
| Session | partition_scan_p100_touch1 | close | 1 | 40 | 81.0 | 97.4 | 12,221 | 1,103 | 161.4 | 37 |
| Session | partition_scan_p100_touch2 | close | 1 | 40 | 84.2 | 92.5 | 11,749 | 1,135 | 164.7 | 37 |
| Session | partition_scan_p100_touchmany | close | 1 | 40 | 378.1 | 418.4 | 2,552 | 4,111 | 456.1 | 204 |
| Session | partition_scan_with_retention | close | 2 | 80 | 581.4 | 666.4 | 3,248 | 1,470 | 226.1 | 582 |
| Session | concurrency_disjoint | close | 1 | 200 | 1,057.0 | 1,223.9 | 936 | 220 | 69.8 | 24 |
| Session | concurrency_disjoint | close | 2 | 400 | 2,098.0 | 3,181.5 | 1,106 | 102 | 30.5 | 31 |
| Session | concurrency_disjoint | close | 4 | 800 | 2,859.5 | 3,923.5 | 1,547 | 45 | 12.1 | 48 |
| Session | concurrency_disjoint | close | 8 | 1600 | 2,870.2 | 3,333.4 | 3,027 | 19 | 4.0 | 79 |
| Session | concurrency_disjoint | close | 16 | 3200 | 2,121.2 | 2,846.1 | 7,327 | 8 | 1.3 | 114 |
| Session | concurrency_hot_key | close | 4 | 800 | 1,212.0 | 23,849.6 | 898 | 100 | 24.9 | 148 |
| Session | concurrency_skew | close | 4 | 800 | 2,285.7 | 3,885.9 | 1,588 | 45 | 13.0 | 64 |
| Session | concurrency_long_cursor | close | 4 | 800 | 0.1 | 0.3 | 1,921 | 35 | 10.0 | 52 |
| Session | concurrency_commit_bursts | close | 4 | 800 | 9,142.9 | 14,267.0 | 412 | 1,292 | 252.9 | 9,226 |
| Session | pk_read | close | 1 | 200 | 3.2 | 5.6 | 248,540 | 42 | 5.1 | 4 |
| Session | pk_read | close | 1 | 200 | 5.6 | 24.2 | 159,134 | 45 | 11.9 | 699 |
| Session | pk_read | close | 1 | 200 | 2.9 | 5.6 | 258,164 | 42 | 5.1 | 4 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 1,854.6 | 2,266.2 | 525 | 5,455 | 733.8 | 374 |
| Physical | scan_w12_p3_s10 | close | 1 | 40 | 1,858.1 | 2,240.7 | 526 | 4,854 | 576.0 | 339 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 1,858.6 | 1,927.7 | 528 | 5,447 | 654.5 | 342 |
| Wire | pk_read | close | 1 | 200 | 238.5 | 405.8 | 3,945 | 928 | 132.6 | 48 |
| Wire | pk_read | end_to_end | 1 | 200 | 7,996.5 | 8,694.6 | 126 | 1,533 | 318.7 | 112 |
| Session | slow_reader | close | 2 | 60 | 9,156.2 | 10,534.2 | 216 | 1,164 | 219.1 | 649 |
| Wire | disconnected_reader | end_to_end | 1 | 30 | 17,563.3 | 18,671.0 | 57 | 7,591 | 1,055.7 | 315 |

## layers/layers-memory-quick.json

| layer | workload | variant | thr | ops | p50 us | p99 us | ops/s | allocs/op | KiB/op | peak KiB |
|---|---|---|---|---|---|---|---|---|---|---|
| Redb | pk_read | close | 1 | 200 | 0.3 | 0.7 | 2,270,148 | 2 | 0.2 | 2 |
| Redb | pk_read | end_to_end | 1 | 200 | 0.8 | 1.0 | 1,120,448 | 10 | 0.2 | 2 |
| OrderedKv | pk_read | close | 1 | 200 | 0.6 | 1.4 | 1,438,849 | 2 | 0.2 | 2 |
| OrderedKv | pk_read | end_to_end | 1 | 200 | 0.4 | 0.7 | 1,941,748 | 4 | 0.5 | 2 |
| Transaction | pk_read | close | 1 | 200 | 0.3 | 0.5 | 2,635,046 | 2 | 0.2 | 2 |
| Transaction | pk_read | end_to_end | 1 | 200 | 0.8 | 1.1 | 994,530 | 4 | 0.5 | 2 |
| RowStore | pk_read | close | 1 | 200 | 2.0 | 2.4 | 478,813 | 11 | 1.0 | 2 |
| RowStore | pk_read | end_to_end | 1 | 200 | 2.1 | 2.5 | 446,030 | 15 | 1.4 | 2 |
| Physical | pk_read | close | 1 | 200 | 23.8 | 31.7 | 41,248 | 278 | 19.4 | 10 |
| Physical | pk_read | end_to_end | 1 | 200 | 47.4 | 80.0 | 20,263 | 387 | 48.1 | 23 |
| Session | pk_read | close | 1 | 200 | 2.2 | 2.8 | 441,014 | 32 | 1.4 | 2 |
| Session | pk_read | end_to_end | 1 | 200 | 1.8 | 2.2 | 524,521 | 23 | 1.3 | 2 |
| Wire | pk_read | close | 1 | 200 | 240.8 | 335.9 | 4,059 | 917 | 125.1 | 41 |
| Wire | pk_read | end_to_end | 1 | 200 | 7,966.3 | 9,295.9 | 125 | 1,501 | 303.7 | 108 |
| Redb | write_chain | close | 1 | 200 | 17.7 | 23.2 | 57,554 | 93 | 64.6 | 124 |
| OrderedKv | write_chain | close | 1 | 200 | 1.0 | 2.8 | 853,606 | 8 | 0.7 | 109 |
| Transaction | write_chain | close | 1 | 200 | 4.4 | 8.1 | 213,402 | 56 | 5.5 | 110 |
| RowStore | write_chain | close | 1 | 200 | 7.2 | 10.3 | 134,971 | 91 | 6.9 | 114 |
| Session | write_chain | close | 1 | 200 | 12.8 | 30.3 | 65,451 | 158 | 10.4 | 115 |
| Session | write_chain | end_to_end | 1 | 200 | 14.7 | 21.2 | 66,221 | 180 | 13.0 | 115 |
| Wire | write_chain | close | 1 | 200 | 315.2 | 457.1 | 3,083 | 1,084 | 157.8 | 157 |
| Wire | write_chain | end_to_end | 1 | 200 | 8,111.2 | 9,099.8 | 125 | 1,728 | 347.3 | 202 |
| RowStore | scan_w12_p3_s10 | close | 1 | 40 | 963.5 | 1,168.2 | 1,014 | 8,672 | 1,645.1 | 993 |
| Physical | scan_w12_p3_s10 | close | 1 | 40 | 326.0 | 442.5 | 2,952 | 1,494 | 251.5 | 147 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 324.3 | 340.0 | 3,008 | 1,283 | 266.0 | 153 |
| Wire | scan_w12_p3_s10 | close | 1 | 40 | 1,143.3 | 1,618.9 | 831 | 6,866 | 715.7 | 288 |
| RowStore | scan_g07_num_c_signed | close | 1 | 40 | 799.5 | 1,011.6 | 1,217 | 7,040 | 1,552.2 | 856 |
| Physical | scan_g07_num_c_signed | close | 1 | 40 | 408.4 | 427.6 | 2,375 | 2,060 | 389.3 | 237 |
| Session | scan_g07_num_c_signed | close | 1 | 40 | 421.7 | 460.9 | 2,294 | 2,697 | 540.7 | 330 |
| Redb | write_chain | close | 1 | 200 | 16.8 | 26.0 | 60,161 | 93 | 64.6 | 124 |
| OrderedKv | write_chain | close | 1 | 200 | 1.5 | 4.8 | 561,798 | 8 | 0.7 | 109 |
| Transaction | write_chain | close | 1 | 200 | 4.2 | 5.6 | 231,107 | 56 | 5.5 | 110 |
| RowStore | write_chain | close | 1 | 200 | 6.8 | 10.8 | 142,949 | 91 | 6.9 | 114 |
| Session | write_chain | close | 1 | 200 | 14.2 | 30.9 | 66,399 | 158 | 10.4 | 115 |
| Session | write_chain | end_to_end | 1 | 200 | 14.9 | 22.1 | 63,914 | 180 | 13.0 | 115 |
| Wire | write_chain | close | 1 | 200 | 326.6 | 465.0 | 3,032 | 1,084 | 157.8 | 157 |
| Wire | write_chain | end_to_end | 1 | 200 | 7,943.7 | 8,673.1 | 126 | 1,728 | 347.3 | 195 |
| Session | partition_scan_p10_touch1 | close | 1 | 40 | 19.0 | 40.1 | 42,969 | 315 | 31.1 | 6 |
| Session | concurrency_disjoint | close | 2 | 400 | 16.4 | 34.3 | 112,249 | 61 | 5.7 | 11 |
| Session | pk_read | close | 1 | 200 | 3.5 | 6.2 | 292,869 | 32 | 1.4 | 2 |
| Session | pk_read | close | 1 | 200 | 2.2 | 3.6 | 437,828 | 32 | 1.4 | 2 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 306.4 | 331.4 | 3,181 | 1,283 | 266.0 | 153 |

## instrument/layers-file-quick-instrumented.json

| layer | workload | variant | thr | ops | p50 us | p99 us | ops/s | allocs/op | KiB/op | peak KiB |
|---|---|---|---|---|---|---|---|---|---|---|
| Redb | pk_read | close | 1 | 200 | 0.4 | 1.2 | 1,926,782 | 2 | 0.2 | 2 |
| Redb | pk_read | end_to_end | 1 | 200 | 0.9 | 3.4 | 933,271 | 10 | 0.2 | 2 |
| OrderedKv | pk_read | close | 1 | 200 | 0.5 | 1.1 | 1,694,915 | 3 | 0.2 | 2 |
| OrderedKv | pk_read | end_to_end | 1 | 200 | 1.2 | 1.4 | 807,428 | 14 | 4.2 | 4 |
| Transaction | pk_read | close | 1 | 200 | 0.5 | 0.6 | 1,814,882 | 3 | 0.2 | 2 |
| Transaction | pk_read | end_to_end | 1 | 200 | 1.5 | 1.8 | 611,808 | 14 | 4.2 | 4 |
| RowStore | pk_read | close | 1 | 200 | 1.2 | 1.5 | 822,030 | 12 | 1.1 | 2 |
| RowStore | pk_read | end_to_end | 1 | 200 | 2.3 | 7.3 | 392,234 | 25 | 5.2 | 4 |
| Physical | pk_read | close | 1 | 200 | 21.5 | 59.5 | 40,884 | 279 | 19.4 | 10 |
| Physical | pk_read | end_to_end | 1 | 200 | 51.7 | 94.0 | 17,821 | 397 | 51.8 | 27 |
| Session | pk_read | close | 1 | 200 | 3.2 | 7.4 | 286,410 | 42 | 5.1 | 4 |
| Session | pk_read | end_to_end | 1 | 200 | 2.8 | 3.2 | 343,053 | 33 | 5.0 | 4 |
| Wire | pk_read | close | 1 | 200 | 251.5 | 362.2 | 3,863 | 929 | 132.6 | 43 |
| Wire | pk_read | end_to_end | 1 | 200 | 8,154.0 | 8,809.1 | 124 | 1,534 | 318.8 | 111 |
| Redb | write_chain | close | 1 | 200 | 912.5 | 1,198.1 | 1,068 | 93 | 64.6 | 124 |
| OrderedKv | write_chain | close | 1 | 200 | 915.9 | 1,354.5 | 1,046 | 101 | 65.4 | 124 |
| Transaction | write_chain | close | 1 | 200 | 918.9 | 1,236.2 | 986 | 152 | 74.0 | 127 |
| RowStore | write_chain | close | 1 | 200 | 921.1 | 1,393.6 | 987 | 196 | 77.2 | 143 |
| Session | write_chain | close | 1 | 200 | 923.1 | 1,231.2 | 987 | 263 | 80.6 | 144 |
| Session | write_chain | end_to_end | 1 | 200 | 923.4 | 1,204.7 | 1,022 | 285 | 83.2 | 144 |
| Wire | write_chain | close | 1 | 200 | 1,365.0 | 1,848.4 | 706 | 1,189 | 227.8 | 181 |
| Wire | write_chain | end_to_end | 1 | 200 | 9,157.4 | 10,406.0 | 109 | 1,854 | 424.9 | 220 |
| RowStore | scan_w12_p3_s10 | close | 1 | 40 | 1,006.4 | 1,155.9 | 1,003 | 8,807 | 1,656.6 | 993 |
| Physical | scan_w12_p3_s10 | close | 1 | 40 | 411.9 | 445.0 | 2,379 | 1,637 | 263.7 | 147 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 390.9 | 430.9 | 2,499 | 1,437 | 285.6 | 157 |
| Wire | scan_w12_p3_s10 | close | 1 | 40 | 1,187.4 | 1,496.6 | 820 | 7,018 | 731.8 | 289 |
| RowStore | scan_g07_num_c_signed | close | 1 | 40 | 680.7 | 1,145.1 | 1,255 | 7,174 | 1,563.7 | 856 |
| Physical | scan_g07_num_c_signed | close | 1 | 40 | 506.2 | 532.7 | 1,920 | 2,212 | 402.2 | 237 |
| Session | scan_g07_num_c_signed | close | 1 | 40 | 519.3 | 540.4 | 1,877 | 2,860 | 561.0 | 334 |
| Redb | write_chain | close | 1 | 200 | 912.9 | 1,189.2 | 1,073 | 93 | 64.6 | 124 |
| OrderedKv | write_chain | close | 1 | 200 | 922.9 | 1,226.9 | 1,012 | 101 | 65.4 | 124 |
| Transaction | write_chain | close | 1 | 200 | 917.7 | 1,353.8 | 1,009 | 152 | 74.0 | 127 |
| RowStore | write_chain | close | 1 | 200 | 922.2 | 1,219.6 | 1,027 | 196 | 77.2 | 143 |
| Session | write_chain | close | 1 | 200 | 919.6 | 1,223.6 | 1,022 | 263 | 80.6 | 144 |
| Session | write_chain | end_to_end | 1 | 200 | 929.6 | 1,218.5 | 990 | 285 | 83.2 | 144 |
| Wire | write_chain | close | 1 | 200 | 1,361.7 | 1,657.1 | 739 | 1,189 | 227.8 | 181 |
| Wire | write_chain | end_to_end | 1 | 200 | 9,307.5 | 10,231.9 | 108 | 1,854 | 424.9 | 220 |
| Session | partition_scan_p10_touch1 | close | 1 | 40 | 22.0 | 32.6 | 43,908 | 332 | 38.9 | 9 |
| Session | concurrency_disjoint | close | 2 | 400 | 1,983.6 | 3,169.4 | 1,094 | 102 | 29.9 | 32 |
| Session | pk_read | close | 1 | 200 | 3.0 | 5.1 | 312,549 | 42 | 5.1 | 4 |
| Session | pk_read | close | 1 | 200 | 3.0 | 5.3 | 310,994 | 42 | 5.1 | 4 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 389.6 | 413.4 | 2,521 | 1,437 | 285.6 | 157 |

## Engine stage time per operation (instrumented build)

Nanoseconds per operation spent in each instrumented phase, largest first, and the non-zero plan counters (which access paths and caches the statements used).

| layer | workload | variant | stages (ns/op) | plan counters |
|---|---|---|---|---|
| Transaction | pk_read | close | Overlay 386 |  |
| Transaction | pk_read | end_to_end | Overlay 738; PartitionSnapshot 248; ReadGateWait 30; CatalogPin 26 |  |
| RowStore | pk_read | close | Overlay 370 |  |
| RowStore | pk_read | end_to_end | Overlay 840; PartitionSnapshot 308; CatalogPin 30; ReadGateWait 28 |  |
| Physical | pk_read | close | Binding 12,856; Instantiation 1,723; Optimization 903; Overlay 776 |  |
| Physical | pk_read | end_to_end | Binding 18,228; Parse 18,089; Instantiation 2,408; Overlay 2,048; Optimization 1,300; PartitionSnapshot 580; ReadGateWait 35; CatalogPin 27 |  |
| Session | pk_read | close | PartitionSnapshot 340; ReadGateWait 31; CatalogPin 30 | simple_selects=200; point_scans=200; projected_row_decodes=200; program_executions=200 |
| Session | pk_read | end_to_end | PartitionSnapshot 326; ReadGateWait 27; CatalogPin 24 | simple_selects=200; point_scans=200; projected_row_decodes=200; parse_cache_hits=200; program_executions=200 |
| Wire | pk_read | close | Lowering 60,682; Parse 42,054; Binding 28,213; Sink 24,942; Instantiation 15,478; Overlay 3,584; PartitionSnapshot 1,420; ClientEncoding 991; Optimization 934; ReadGateWait 30; CatalogPin 26 |  |
| Wire | pk_read | end_to_end | Sink 130,608; Parse 105,098; Lowering 101,046; Binding 48,204; Instantiation 23,937; Overlay 12,379; PartitionSnapshot 7,314; ClientEncoding 1,957; Optimization 1,800; CatalogPin 294; ReadGateWait 189 |  |
| OrderedKv | write_chain | close | Sync 939,436 |  |
| Transaction | write_chain | close | Publication 987,128; Apply 986,955; Sync 969,679; QueueWait 6,405; PartitionSnapshot 2,664; Validation 2,567; Unlock 1,472; ReadGateWait 90; Completion 76; CatalogPin 34 |  |
| RowStore | write_chain | close | Publication 975,132; Apply 974,879; QueueWait 6,416; Overlay 4,728; Validation 2,896; PartitionSnapshot 1,950; Unlock 1,669; ReadGateWait 90; Completion 77; CatalogPin 33 |  |
| Session | write_chain | close | Publication 956,645; Apply 955,932; QueueWait 6,524; Overlay 4,203; Validation 2,495; PartitionSnapshot 1,763; Unlock 1,753; Completion 541; CatalogPin 42; ReadGateWait 39 |  |
| Session | write_chain | end_to_end | Publication 912,100; Apply 911,435; QueueWait 7,063; Overlay 4,448; Validation 2,628; Unlock 1,804; PartitionSnapshot 1,666; Completion 499; CatalogPin 53; ReadGateWait 43 | parse_cache_hits=200 |
| Wire | write_chain | close | Publication 1,037,413; Apply 1,036,692; Parse 67,252; Sink 50,983; Lowering 10,374; QueueWait 5,708; Overlay 4,230; Validation 3,198; Unlock 2,071; PartitionSnapshot 1,714; Completion 551; ReadGateWait 56; CatalogPin 36 |  |
| Wire | write_chain | end_to_end | Publication 1,041,694; Apply 1,040,706; Sink 158,284; Parse 138,775; Lowering 13,391; Overlay 12,464; QueueWait 7,716; PartitionSnapshot 6,082; Validation 3,872; Unlock 2,348; Completion 798; CatalogPin 342; ReadGateWait 187 |  |
| RowStore | scan_w12_p3_s10 | close | Overlay 319,520 |  |
| Physical | scan_w12_p3_s10 | close | Overlay 337,672; Binding 24,832; Instantiation 4,075; Optimization 1,022 |  |
| Session | scan_w12_p3_s10 | close | Overlay 340,610; Instantiation 3,762; PartitionSnapshot 682; CatalogPin 60; ReadGateWait 60 | generic_selects=40; full_scans=40; projected_row_decodes=80000; program_opens=40 |
| Wire | scan_w12_p3_s10 | close | Overlay 365,645; Sink 83,788; ClientEncoding 83,760; Parse 45,688; Instantiation 14,015 |  |
| RowStore | scan_g07_num_c_signed | close | Overlay 279,525 |  |
| Physical | scan_g07_num_c_signed | close | Overlay 400,505; Binding 23,205; Instantiation 3,845; Optimization 1,092 |  |
| Session | scan_g07_num_c_signed | close | Overlay 399,828; Instantiation 3,678; PartitionSnapshot 775; CatalogPin 102; ReadGateWait 62 | generic_selects=40; full_scans=40; projected_row_decodes=80000; program_opens=40 |
| OrderedKv | write_chain | close | Sync 968,156 |  |
| Transaction | write_chain | close | Publication 964,918; Apply 964,742; Sync 947,880; QueueWait 6,399; PartitionSnapshot 2,541; Validation 2,485; Unlock 1,474; Completion 82; ReadGateWait 78; CatalogPin 43 |  |
| RowStore | write_chain | close | Publication 933,868; Apply 933,607; QueueWait 6,717; Overlay 4,551; Validation 2,775; PartitionSnapshot 2,152; Unlock 1,824; ReadGateWait 86; Completion 84; CatalogPin 38 |  |
| Session | write_chain | close | Publication 918,684; Apply 918,012; QueueWait 7,106; Overlay 4,581; Validation 2,608; PartitionSnapshot 1,982; Unlock 1,728; Completion 516; CatalogPin 48; ReadGateWait 42 |  |
| Session | write_chain | end_to_end | Publication 946,315; Apply 945,630; QueueWait 6,709; Overlay 4,184; Validation 2,662; Unlock 2,060; PartitionSnapshot 1,516; Completion 520; CatalogPin 50; ReadGateWait 40 | parse_cache_hits=200 |
| Wire | write_chain | close | Publication 973,506; Apply 972,776; Parse 61,368; Sink 49,368; Lowering 10,082; QueueWait 6,502; Overlay 3,974; Validation 3,427; Unlock 1,870; PartitionSnapshot 1,380; Completion 570; ReadGateWait 40; CatalogPin 37 |  |
| Wire | write_chain | end_to_end | Publication 1,052,271; Apply 1,051,214; Sink 154,490; Parse 137,056; Lowering 14,656; Overlay 12,451; QueueWait 7,700; PartitionSnapshot 6,224; Validation 4,238; Unlock 2,340; Completion 840; CatalogPin 280; ReadGateWait 156 |  |
| Session | partition_scan_p10_touch1 | close | Instantiation 14,058; Overlay 3,795; PartitionSnapshot 500; CatalogPin 55; ReadGateWait 50 | generic_selects=40; full_scans=40; projected_row_decodes=200; partitions_pruned=360; program_opens=40 |
| Session | concurrency_disjoint | close | Publication 441,559; Apply 441,131; QueueWait 183,518; ReadGateWait 176,871; Overlay 2,119; Instantiation 1,856; PartitionSnapshot 1,140; Validation 915; Unlock 583; Completion 350; CatalogPin 45 |  |
| Session | pk_read | close | PartitionSnapshot 283; ReadGateWait 30; CatalogPin 27 | simple_selects=200; point_scans=200; projected_row_decodes=200; program_executions=200 |
| Session | pk_read | close | PartitionSnapshot 283; ReadGateWait 34; CatalogPin 24 | simple_selects=200; point_scans=200; projected_row_decodes=200; program_executions=200 |
| Session | scan_w12_p3_s10 | close | Overlay 336,715; Instantiation 3,782; PartitionSnapshot 705; CatalogPin 70; ReadGateWait 55 | generic_selects=40; full_scans=40; projected_row_decodes=80000; program_opens=40 |

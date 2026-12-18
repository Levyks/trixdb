# Layer grid
Each workload is the same logical work measured at each engine layer (Redb, OrderedKv, Transaction, RowStore, Physical, Session, Wire). Latency in microseconds per operation; allocations per operation. Grid runs use 200 ops/thread, so p99 is indicative only. Instrumented rows carry probe overhead.

## layers/layers-file-grid.json

| layer | workload | variant | thr | ops | p50 us | p99 us | ops/s | allocs/op | KiB/op | peak KiB |
|---|---|---|---|---|---|---|---|---|---|---|
| Redb | pk_read | close | 1 | 200 | 0.5 | 0.9 | 1,826,484 | 2 | 0.2 | 2 |
| Redb | pk_read | end_to_end | 1 | 200 | 0.9 | 1.2 | 985,222 | 10 | 0.2 | 2 |
| OrderedKv | pk_read | close | 1 | 200 | 0.6 | 1.1 | 1,431,639 | 3 | 0.2 | 2 |
| OrderedKv | pk_read | end_to_end | 1 | 200 | 1.1 | 1.4 | 835,073 | 14 | 4.2 | 4 |
| Transaction | pk_read | close | 1 | 200 | 0.4 | 0.6 | 2,016,129 | 3 | 0.2 | 2 |
| Transaction | pk_read | end_to_end | 1 | 200 | 1.2 | 1.4 | 774,293 | 14 | 4.2 | 4 |
| RowStore | pk_read | close | 1 | 200 | 1.2 | 2.1 | 747,943 | 12 | 1.1 | 2 |
| RowStore | pk_read | end_to_end | 1 | 200 | 2.2 | 3.4 | 436,015 | 25 | 5.2 | 4 |
| Physical | pk_read | close | 1 | 200 | 21.7 | 29.1 | 45,209 | 279 | 19.4 | 10 |
| Physical | pk_read | end_to_end | 1 | 200 | 50.7 | 67.5 | 19,299 | 397 | 51.8 | 27 |
| Session | pk_read | close | 1 | 200 | 5.6 | 6.3 | 173,777 | 83 | 8.5 | 5 |
| Session | pk_read | end_to_end | 1 | 200 | 4.5 | 6.4 | 216,029 | 74 | 8.5 | 5 |
| Wire | pk_read | close | 1 | 200 | 250.5 | 354.1 | 3,956 | 928 | 132.6 | 48 |
| Wire | pk_read | end_to_end | 1 | 200 | 7,873.3 | 8,877.7 | 127 | 1,533 | 318.6 | 111 |
| RowStore | scan_w12_p3_s10 | close | 1 | 40 | 4,920.1 | 5,538.0 | 200 | 43,748 | 10,094.8 | 5,589 |
| Physical | scan_w12_p3_s10 | close | 1 | 40 | 1,827.3 | 1,884.2 | 536 | 4,854 | 576.0 | 339 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 1,833.5 | 1,912.8 | 534 | 5,455 | 733.8 | 374 |
| Wire | scan_w12_p3_s10 | close | 1 | 40 | 4,784.7 | 5,416.3 | 206 | 29,376 | 2,506.9 | 495 |
| RowStore | scan_w12_p2_s10 | close | 1 | 40 | 4,109.2 | 4,658.8 | 249 | 31,732 | 9,994.2 | 5,531 |
| Physical | scan_w12_p2_s10 | close | 1 | 40 | 1,749.2 | 2,012.7 | 562 | 2,834 | 531.9 | 301 |
| Session | scan_w12_p2_s10 | close | 1 | 40 | 1,751.7 | 2,484.1 | 559 | 3,436 | 690.5 | 368 |
| Wire | scan_w12_p2_s10 | close | 1 | 40 | 4,342.2 | 5,166.9 | 226 | 22,171 | 2,170.7 | 438 |
| RowStore | scan_w64_p3_s10 | close | 1 | 40 | 11,206.9 | 11,921.5 | 89 | 41,068 | 31,821.2 | 21,782 |
| Physical | scan_w64_p3_s10 | close | 1 | 40 | 5,003.7 | 5,844.7 | 200 | 14,001 | 2,734.8 | 1,175 |
| Session | scan_w64_p3_s10 | close | 1 | 40 | 5,071.7 | 6,210.2 | 196 | 12,987 | 2,812.6 | 1,210 |
| Wire | scan_w64_p3_s10 | close | 1 | 40 | 8,559.0 | 9,506.7 | 116 | 39,037 | 4,781.1 | 1,364 |
| RowStore | scan_w12_p12_s10 | close | 1 | 40 | 5,888.3 | 6,721.6 | 166 | 67,780 | 10,516.8 | 5,704 |
| Physical | scan_w12_p12_s10 | close | 1 | 40 | 2,115.4 | 2,178.0 | 457 | 8,926 | 890.6 | 636 |
| Session | scan_w12_p12_s10 | close | 1 | 40 | 2,168.9 | 2,248.1 | 447 | 9,520 | 1,295.2 | 839 |
| Wire | scan_w12_p12_s10 | close | 1 | 40 | 8,338.2 | 10,282.2 | 117 | 95,377 | 7,058.4 | 1,193 |
| RowStore | scan_w64_p64_s10 | close | 1 | 40 | 28,737.6 | 37,027.3 | 34 | 293,404 | 35,195.5 | 24,384 |
| Physical | scan_w64_p64_s10 | close | 1 | 40 | 7,309.2 | 8,008.2 | 128 | 56,497 | 4,955.8 | 3,231 |
| Session | scan_w64_p64_s10 | close | 1 | 40 | 7,648.1 | 9,577.3 | 121 | 55,520 | 6,883.6 | 4,323 |
| Wire | scan_w64_p64_s10 | close | 1 | 40 | 34,892.1 | 37,520.9 | 28 | 482,839 | 35,733.6 | 5,936 |
| RowStore | scan_w12_p3_s0 | close | 1 | 40 | 3,849.5 | 4,409.9 | 257 | 40,715 | 9,940.8 | 5,589 |
| Physical | scan_w12_p3_s0 | close | 1 | 40 | 1,512.5 | 1,541.9 | 660 | 1,246 | 94.0 | 18 |
| Session | scan_w12_p3_s0 | close | 1 | 40 | 1,473.9 | 1,522.5 | 676 | 831 | 78.0 | 10 |
| Wire | scan_w12_p3_s0 | close | 1 | 40 | 1,967.8 | 2,540.8 | 506 | 1,178 | 161.9 | 26 |
| RowStore | scan_w12_p3_s1 | close | 1 | 40 | 3,819.0 | 4,918.3 | 256 | 41,051 | 9,958.3 | 5,589 |
| Physical | scan_w12_p3_s1 | close | 1 | 40 | 1,549.1 | 1,805.3 | 634 | 1,738 | 195.9 | 73 |
| Session | scan_w12_p3_s1 | close | 1 | 40 | 1,613.4 | 1,648.0 | 618 | 1,438 | 199.4 | 80 |
| Wire | scan_w12_p3_s1 | close | 1 | 40 | 2,318.6 | 2,654.5 | 426 | 4,665 | 481.7 | 169 |
| RowStore | scan_w12_p3_s10 | close | 1 | 40 | 3,932.1 | 4,656.2 | 248 | 43,748 | 10,094.8 | 5,589 |
| Physical | scan_w12_p3_s10 | close | 1 | 40 | 1,889.6 | 2,137.5 | 519 | 4,854 | 576.0 | 339 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 1,845.4 | 2,330.8 | 528 | 5,455 | 733.8 | 374 |
| Wire | scan_w12_p3_s10 | close | 1 | 40 | 4,687.3 | 5,154.0 | 209 | 29,376 | 2,506.9 | 495 |
| RowStore | scan_w12_p3_s50 | close | 1 | 40 | 4,385.6 | 4,951.7 | 216 | 55,922 | 10,857.8 | 5,589 |
| Physical | scan_w12_p3_s50 | close | 1 | 40 | 2,816.7 | 2,928.7 | 336 | 17,199 | 1,363.2 | 911 |
| Session | scan_w12_p3_s50 | close | 1 | 40 | 3,030.9 | 3,631.4 | 309 | 21,860 | 2,364.1 | 1,550 |
| Wire | scan_w12_p3_s50 | close | 1 | 40 | 16,310.0 | 22,580.0 | 58 | 139,273 | 10,725.4 | 1,113 |
| RowStore | scan_w12_p3_s100 | close | 1 | 40 | 4,908.4 | 5,925.8 | 189 | 70,728 | 11,761.3 | 6,200 |
| Physical | scan_w12_p3_s100 | close | 1 | 40 | 3,980.5 | 4,253.1 | 233 | 32,214 | 2,295.9 | 1,594 |
| Session | scan_w12_p3_s100 | close | 1 | 40 | 4,583.5 | 5,584.2 | 203 | 41,811 | 4,297.7 | 3,070 |
| Wire | scan_w12_p3_s100 | close | 1 | 40 | 29,661.4 | 34,363.0 | 33 | 272,978 | 20,686.0 | 1,781 |
| RowStore | scan_g07_num_c_signed | close | 1 | 40 | 3,278.6 | 4,232.8 | 294 | 35,690 | 9,790.7 | 4,906 |
| Physical | scan_g07_num_c_signed | close | 1 | 40 | 2,203.1 | 2,280.8 | 439 | 6,894 | 929.7 | 529 |
| Session | scan_g07_num_c_signed | close | 1 | 40 | 2,421.0 | 2,688.2 | 399 | 11,515 | 1,920.8 | 1,159 |
| RowStore | scan_g07_num_c_dec_int | close | 1 | 40 | 3,130.9 | 3,708.7 | 307 | 35,690 | 9,790.7 | 4,906 |
| Physical | scan_g07_num_c_dec_int | close | 1 | 40 | 2,190.1 | 2,283.1 | 443 | 6,894 | 929.7 | 529 |
| Session | scan_g07_num_c_dec_int | close | 1 | 40 | 2,479.7 | 2,650.5 | 390 | 11,515 | 1,920.8 | 1,159 |
| RowStore | scan_g07_num_c_dec_frac | close | 1 | 40 | 3,682.0 | 4,176.5 | 210 | 54,703 | 9,977.3 | 4,906 |
| Physical | scan_g07_num_c_dec_frac | close | 1 | 40 | 2,471.6 | 2,587.0 | 287 | 25,907 | 1,116.3 | 529 |
| Session | scan_g07_num_c_dec_frac | close | 1 | 40 | 2,712.9 | 2,814.4 | 268 | 30,528 | 2,107.3 | 1,159 |
| RowStore | scan_g07_num_c_text | close | 1 | 40 | 3,850.4 | 4,403.9 | 246 | 55,616 | 9,965.8 | 4,994 |
| Physical | scan_g07_num_c_text | close | 1 | 40 | 2,501.5 | 2,555.6 | 379 | 16,820 | 1,016.9 | 573 |
| Session | scan_g07_num_c_text | close | 1 | 40 | 2,730.4 | 2,938.8 | 348 | 21,441 | 2,008.0 | 1,247 |
| RowStore | scan_g07_num_c_time | close | 1 | 40 | 3,096.3 | 3,458.9 | 313 | 35,690 | 9,790.7 | 4,906 |
| Physical | scan_g07_num_c_time | close | 1 | 40 | 2,264.7 | 2,565.5 | 424 | 6,894 | 929.7 | 529 |
| Session | scan_g07_num_c_time | close | 1 | 40 | 2,482.4 | 2,614.6 | 390 | 11,515 | 1,920.8 | 1,159 |
| RowStore | scan_g07_num_c_w16+c_w32+c_signed | close | 1 | 40 | 3,374.8 | 4,893.8 | 285 | 35,690 | 10,101.0 | 4,906 |
| Physical | scan_g07_num_c_w16+c_w32+c_signed | close | 1 | 40 | 2,465.2 | 2,684.0 | 390 | 6,900 | 1,241.5 | 840 |
| Session | scan_g07_num_c_w16+c_w32+c_signed | close | 1 | 40 | 2,606.2 | 3,138.4 | 365 | 11,521 | 2,231.5 | 1,470 |
| Redb | write_chain | close | 1 | 200 | 851.8 | 1,210.4 | 1,104 | 96 | 72.7 | 110 |
| OrderedKv | write_chain | close | 1 | 200 | 853.9 | 2,535.7 | 1,065 | 104 | 73.8 | 106 |
| Transaction | write_chain | close | 1 | 200 | 956.8 | 1,299.3 | 1,019 | 155 | 82.4 | 109 |
| RowStore | write_chain | close | 1 | 200 | 962.0 | 1,205.9 | 1,041 | 198 | 82.1 | 122 |
| Session | write_chain | close | 1 | 200 | 962.7 | 1,228.1 | 999 | 265 | 85.6 | 122 |
| Session | write_chain | end_to_end | 1 | 200 | 961.9 | 1,200.6 | 1,022 | 287 | 88.2 | 122 |
| Wire | write_chain | close | 1 | 200 | 1,305.3 | 1,641.1 | 755 | 1,191 | 232.3 | 143 |
| Wire | write_chain | end_to_end | 1 | 200 | 9,174.5 | 10,589.6 | 109 | 1,855 | 429.5 | 202 |
| Redb | write_chain | close | 1 | 200 | 1,441.8 | 2,122.3 | 682 | 158 | 282.5 | 1,886 |
| OrderedKv | write_chain | close | 1 | 200 | 1,427.2 | 1,990.9 | 707 | 222 | 292.6 | 1,893 |
| Transaction | write_chain | close | 1 | 200 | 1,472.6 | 1,888.1 | 674 | 520 | 324.1 | 1,906 |
| RowStore | write_chain | close | 1 | 200 | 1,595.7 | 2,142.1 | 604 | 854 | 334.7 | 1,832 |
| Session | write_chain | close | 1 | 200 | 1,702.5 | 2,514.6 | 564 | 1,130 | 355.3 | 1,831 |
| Session | write_chain | end_to_end | 1 | 200 | 1,682.4 | 2,553.0 | 584 | 1,828 | 430.7 | 1,832 |
| Wire | write_chain | close | 1 | 200 | 3,909.0 | 4,866.6 | 254 | 9,542 | 1,606.4 | 1,839 |
| Wire | write_chain | end_to_end | 1 | 200 | 11,700.9 | 12,804.7 | 86 | 10,209 | 1,805.0 | 1,915 |
| Redb | write_chain | close | 1 | 200 | 3,353.3 | 7,578.7 | 283 | 462 | 1,261.3 | 5,570 |
| OrderedKv | write_chain | close | 1 | 200 | 3,260.8 | 7,555.8 | 293 | 1,069 | 1,301.0 | 5,661 |
| Transaction | write_chain | close | 1 | 200 | 3,680.9 | 8,092.8 | 261 | 3,772 | 1,543.4 | 5,787 |
| RowStore | write_chain | close | 1 | 200 | 4,315.3 | 8,553.8 | 225 | 7,056 | 1,706.3 | 5,749 |
| Session | write_chain | close | 1 | 200 | 4,871.9 | 8,877.7 | 203 | 9,321 | 1,867.1 | 5,743 |
| Session | write_chain | end_to_end | 1 | 200 | 5,485.1 | 8,873.4 | 180 | 16,853 | 2,693.4 | 5,749 |
| Wire | write_chain | close | 1 | 200 | 21,708.7 | 27,449.0 | 46 | 92,657 | 14,171.6 | 5,749 |
| Wire | write_chain | end_to_end | 1 | 200 | 32,708.7 | 37,993.5 | 30 | 93,330 | 14,383.0 | 5,838 |
| Session | write_variant | close | 1 | 200 | 1,282.1 | 1,858.4 | 748 | 2,093 | 422.2 | 3,185 |
| Session | write_variant | close | 1 | 200 | 7,202.5 | 11,370.7 | 136 | 5,186 | 2,716.8 | 6,436 |
| Session | write_variant | close | 1 | 200 | 24,043.9 | 32,463.8 | 41 | 14,466 | 9,610.9 | 17,672 |
| Session | write_variant | close | 1 | 200 | 2,660.5 | 3,373.2 | 373 | 7,866 | 1,054.2 | 6,047 |
| Session | write_variant | close | 1 | 200 | 1,513.0 | 2,395.5 | 626 | 4,829 | 561.2 | 3,201 |
| Session | write_variant | close | 1 | 200 | 1,288.5 | 2,463.4 | 731 | 2,092 | 418.8 | 3,186 |
| Session | write_variant | close | 1 | 200 | 2,906.5 | 4,174.1 | 335 | 28,871 | 2,230.1 | 3,195 |
| Session | partition_scan_p1_touch1 | close | 1 | 40 | 40.4 | 45.1 | 23,699 | 535 | 74.8 | 37 |
| Session | partition_scan_p10_touch1 | close | 1 | 40 | 21.0 | 26.9 | 46,647 | 332 | 38.9 | 9 |
| Session | partition_scan_p10_touch2 | close | 1 | 40 | 24.7 | 32.2 | 39,397 | 379 | 45.3 | 13 |
| Session | partition_scan_p10_touchmany | close | 1 | 40 | 49.1 | 59.0 | 19,523 | 631 | 71.0 | 27 |
| Session | partition_scan_p100_touch1 | close | 1 | 40 | 80.5 | 86.1 | 12,271 | 1,103 | 161.4 | 37 |
| Session | partition_scan_p100_touch2 | close | 1 | 40 | 83.0 | 104.7 | 11,738 | 1,135 | 164.7 | 37 |
| Session | partition_scan_p100_touchmany | close | 1 | 40 | 381.3 | 403.9 | 2,527 | 4,111 | 456.1 | 204 |
| Session | concurrency_disjoint | close | 1 | 200 | 1,076.8 | 1,320.7 | 937 | 220 | 69.8 | 24 |
| Session | concurrency_disjoint | close | 2 | 400 | 1,933.0 | 3,255.0 | 1,147 | 101 | 29.9 | 32 |
| Session | concurrency_disjoint | close | 4 | 800 | 2,165.7 | 3,387.6 | 1,671 | 44 | 11.2 | 52 |
| Session | concurrency_disjoint | close | 8 | 1600 | 2,860.3 | 3,644.2 | 3,026 | 19 | 4.1 | 90 |
| Session | concurrency_disjoint | close | 16 | 3200 | 2,117.6 | 3,000.0 | 7,331 | 8 | 1.3 | 114 |
| Session | concurrency_hot_key | close | 4 | 800 | 1,219.8 | 21,292.0 | 898 | 100 | 25.0 | 168 |
| Session | concurrency_skew | close | 4 | 800 | 2,115.6 | 4,664.2 | 1,751 | 44 | 12.4 | 66 |
| Session | concurrency_long_cursor | close | 4 | 800 | 0.2 | 0.5 | 1,785 | 36 | 10.6 | 35 |
| Session | concurrency_commit_bursts | close | 4 | 800 | 9,084.0 | 13,927.4 | 420 | 1,292 | 253.0 | 8,990 |
| Session | pk_read | close | 1 | 200 | 5.1 | 7.4 | 186,306 | 83 | 8.5 | 5 |
| Session | pk_read | close | 1 | 200 | 7.3 | 17.3 | 129,391 | 86 | 15.3 | 700 |
| Session | slow_reader | close | 2 | 60 | 8,981.9 | 9,929.5 | 220 | 1,164 | 219.1 | 647 |
| Wire | disconnected_reader | end_to_end | 1 | 30 | 17,344.1 | 18,695.1 | 57 | 7,591 | 1,055.5 | 315 |

## layers/layers-memory-quick.json

| layer | workload | variant | thr | ops | p50 us | p99 us | ops/s | allocs/op | KiB/op | peak KiB |
|---|---|---|---|---|---|---|---|---|---|---|
| Redb | pk_read | close | 1 | 200 | 0.5 | 0.8 | 1,552,795 | 2 | 0.2 | 2 |
| Redb | pk_read | end_to_end | 1 | 200 | 0.8 | 1.5 | 1,138,952 | 10 | 0.2 | 2 |
| OrderedKv | pk_read | close | 1 | 200 | 0.5 | 1.2 | 1,686,341 | 2 | 0.2 | 2 |
| OrderedKv | pk_read | end_to_end | 1 | 200 | 0.5 | 0.9 | 1,843,318 | 4 | 0.5 | 2 |
| Transaction | pk_read | close | 1 | 200 | 0.4 | 0.7 | 2,383,790 | 2 | 0.2 | 2 |
| Transaction | pk_read | end_to_end | 1 | 200 | 0.5 | 1.0 | 1,672,241 | 4 | 0.5 | 2 |
| RowStore | pk_read | close | 1 | 200 | 1.0 | 1.3 | 936,330 | 11 | 1.0 | 2 |
| RowStore | pk_read | end_to_end | 1 | 200 | 2.0 | 3.3 | 490,677 | 15 | 1.4 | 2 |
| Physical | pk_read | close | 1 | 200 | 21.0 | 26.7 | 46,953 | 278 | 19.4 | 10 |
| Physical | pk_read | end_to_end | 1 | 200 | 47.7 | 88.2 | 20,143 | 387 | 48.0 | 23 |
| Session | pk_read | close | 1 | 200 | 4.2 | 6.3 | 227,428 | 73 | 4.8 | 2 |
| Session | pk_read | end_to_end | 1 | 200 | 6.6 | 8.0 | 160,282 | 64 | 4.7 | 2 |
| Wire | pk_read | close | 1 | 200 | 221.3 | 367.6 | 4,332 | 917 | 125.0 | 42 |
| Wire | pk_read | end_to_end | 1 | 200 | 7,876.9 | 9,004.4 | 126 | 1,501 | 303.6 | 108 |
| Redb | write_chain | close | 1 | 200 | 17.7 | 37.1 | 53,974 | 93 | 64.6 | 124 |
| OrderedKv | write_chain | close | 1 | 200 | 1.1 | 2.8 | 845,309 | 8 | 0.7 | 109 |
| Transaction | write_chain | close | 1 | 200 | 4.6 | 5.9 | 213,424 | 56 | 5.5 | 110 |
| RowStore | write_chain | close | 1 | 200 | 6.9 | 8.9 | 141,904 | 91 | 6.9 | 114 |
| Session | write_chain | close | 1 | 200 | 13.0 | 20.9 | 73,850 | 158 | 10.4 | 115 |
| Session | write_chain | end_to_end | 1 | 200 | 14.8 | 29.0 | 59,979 | 180 | 13.0 | 115 |
| Wire | write_chain | close | 1 | 200 | 288.6 | 442.1 | 3,331 | 1,084 | 157.8 | 157 |
| Wire | write_chain | end_to_end | 1 | 200 | 7,921.8 | 9,012.0 | 126 | 1,728 | 347.3 | 200 |
| RowStore | scan_w12_p3_s10 | close | 1 | 40 | 1,092.5 | 1,706.5 | 877 | 8,672 | 1,645.1 | 993 |
| Physical | scan_w12_p3_s10 | close | 1 | 40 | 332.5 | 387.1 | 2,909 | 1,494 | 251.5 | 147 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 306.6 | 344.6 | 3,147 | 1,283 | 266.0 | 153 |
| Wire | scan_w12_p3_s10 | close | 1 | 40 | 1,244.4 | 1,409.1 | 797 | 6,866 | 715.7 | 288 |
| RowStore | scan_g07_num_c_signed | close | 1 | 40 | 872.0 | 1,073.5 | 1,104 | 7,040 | 1,552.2 | 856 |
| Physical | scan_g07_num_c_signed | close | 1 | 40 | 424.8 | 571.1 | 2,186 | 2,060 | 389.3 | 237 |
| Session | scan_g07_num_c_signed | close | 1 | 40 | 435.7 | 503.9 | 2,189 | 2,697 | 540.7 | 330 |
| Redb | write_chain | close | 1 | 200 | 17.3 | 23.3 | 58,598 | 93 | 64.6 | 124 |
| OrderedKv | write_chain | close | 1 | 200 | 1.0 | 3.1 | 852,878 | 8 | 0.7 | 109 |
| Transaction | write_chain | close | 1 | 200 | 4.8 | 9.8 | 199,681 | 56 | 5.5 | 110 |
| RowStore | write_chain | close | 1 | 200 | 7.0 | 9.2 | 138,610 | 91 | 6.9 | 114 |
| Session | write_chain | close | 1 | 200 | 12.9 | 20.1 | 74,267 | 158 | 10.4 | 115 |
| Session | write_chain | end_to_end | 1 | 200 | 14.8 | 30.2 | 61,931 | 180 | 13.0 | 115 |
| Wire | write_chain | close | 1 | 200 | 291.3 | 497.5 | 3,289 | 1,084 | 157.8 | 157 |
| Wire | write_chain | end_to_end | 1 | 200 | 7,955.8 | 9,191.3 | 125 | 1,728 | 347.3 | 195 |
| Session | partition_scan_p10_touch1 | close | 1 | 40 | 20.3 | 25.6 | 47,950 | 315 | 31.1 | 6 |
| Session | concurrency_disjoint | close | 2 | 400 | 17.6 | 28.2 | 110,988 | 60 | 5.6 | 11 |
| Session | pk_read | close | 1 | 200 | 4.2 | 8.3 | 188,661 | 73 | 4.8 | 2 |
| Session | pk_read | close | 1 | 200 | 3.9 | 4.2 | 250,031 | 73 | 4.8 | 2 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 306.5 | 407.0 | 3,091 | 1,283 | 266.0 | 153 |

## instrument/layers-file-quick-instrumented.json

| layer | workload | variant | thr | ops | p50 us | p99 us | ops/s | allocs/op | KiB/op | peak KiB |
|---|---|---|---|---|---|---|---|---|---|---|
| Redb | pk_read | close | 1 | 200 | 0.6 | 1.0 | 1,409,443 | 2 | 0.2 | 2 |
| Redb | pk_read | end_to_end | 1 | 200 | 1.4 | 1.7 | 648,298 | 10 | 0.2 | 2 |
| OrderedKv | pk_read | close | 1 | 200 | 0.4 | 0.8 | 1,893,939 | 3 | 0.2 | 2 |
| OrderedKv | pk_read | end_to_end | 1 | 200 | 1.1 | 1.3 | 847,458 | 14 | 4.2 | 4 |
| Transaction | pk_read | close | 1 | 200 | 0.5 | 0.9 | 1,901,141 | 3 | 0.2 | 2 |
| Transaction | pk_read | end_to_end | 1 | 200 | 1.4 | 1.5 | 672,495 | 14 | 4.2 | 4 |
| RowStore | pk_read | close | 1 | 200 | 1.3 | 2.1 | 741,840 | 12 | 1.1 | 2 |
| RowStore | pk_read | end_to_end | 1 | 200 | 2.2 | 2.5 | 442,087 | 25 | 5.2 | 4 |
| Physical | pk_read | close | 1 | 200 | 20.4 | 26.8 | 48,137 | 279 | 19.4 | 10 |
| Physical | pk_read | end_to_end | 1 | 200 | 49.1 | 60.4 | 19,953 | 397 | 51.8 | 27 |
| Session | pk_read | close | 1 | 200 | 8.9 | 10.2 | 122,481 | 83 | 8.6 | 5 |
| Session | pk_read | end_to_end | 1 | 200 | 4.6 | 7.3 | 212,630 | 74 | 8.5 | 5 |
| Wire | pk_read | close | 1 | 200 | 239.3 | 381.5 | 4,009 | 929 | 132.5 | 41 |
| Wire | pk_read | end_to_end | 1 | 200 | 7,949.9 | 8,894.5 | 126 | 1,534 | 318.7 | 112 |
| Redb | write_chain | close | 1 | 200 | 913.1 | 1,189.4 | 1,064 | 93 | 64.6 | 124 |
| OrderedKv | write_chain | close | 1 | 200 | 918.3 | 1,229.7 | 988 | 101 | 65.4 | 124 |
| Transaction | write_chain | close | 1 | 200 | 922.1 | 1,216.2 | 1,018 | 152 | 74.0 | 127 |
| RowStore | write_chain | close | 1 | 200 | 916.8 | 1,201.9 | 1,041 | 196 | 77.2 | 143 |
| Session | write_chain | close | 1 | 200 | 922.8 | 1,340.6 | 983 | 263 | 80.6 | 144 |
| Session | write_chain | end_to_end | 1 | 200 | 920.9 | 1,227.5 | 1,010 | 285 | 83.2 | 144 |
| Wire | write_chain | close | 1 | 200 | 1,354.7 | 1,640.7 | 716 | 1,189 | 227.7 | 181 |
| Wire | write_chain | end_to_end | 1 | 200 | 9,061.2 | 10,865.9 | 110 | 1,854 | 424.8 | 220 |
| RowStore | scan_w12_p3_s10 | close | 1 | 40 | 809.0 | 1,083.2 | 1,132 | 8,807 | 1,656.6 | 993 |
| Physical | scan_w12_p3_s10 | close | 1 | 40 | 413.6 | 494.9 | 2,329 | 1,637 | 263.7 | 147 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 389.5 | 414.7 | 2,512 | 1,437 | 285.6 | 157 |
| Wire | scan_w12_p3_s10 | close | 1 | 40 | 1,160.5 | 1,339.1 | 848 | 7,018 | 731.7 | 288 |
| RowStore | scan_g07_num_c_signed | close | 1 | 40 | 591.8 | 614.3 | 1,651 | 7,174 | 1,563.7 | 856 |
| Physical | scan_g07_num_c_signed | close | 1 | 40 | 497.6 | 602.8 | 1,943 | 2,212 | 402.1 | 237 |
| Session | scan_g07_num_c_signed | close | 1 | 40 | 514.9 | 682.5 | 1,824 | 2,860 | 561.0 | 334 |
| Redb | write_chain | close | 1 | 200 | 912.9 | 1,214.3 | 1,059 | 93 | 64.6 | 124 |
| OrderedKv | write_chain | close | 1 | 200 | 918.2 | 1,363.7 | 1,029 | 101 | 65.4 | 124 |
| Transaction | write_chain | close | 1 | 200 | 1,054.7 | 1,793.8 | 947 | 152 | 74.0 | 127 |
| RowStore | write_chain | close | 1 | 200 | 935.4 | 1,374.1 | 996 | 196 | 77.2 | 143 |
| Session | write_chain | close | 1 | 200 | 924.6 | 1,371.0 | 1,009 | 263 | 80.6 | 144 |
| Session | write_chain | end_to_end | 1 | 200 | 923.8 | 1,220.4 | 1,016 | 285 | 83.2 | 144 |
| Wire | write_chain | close | 1 | 200 | 1,357.5 | 2,090.6 | 721 | 1,189 | 227.7 | 181 |
| Wire | write_chain | end_to_end | 1 | 200 | 9,175.2 | 11,527.4 | 108 | 1,854 | 424.8 | 220 |
| Session | partition_scan_p10_touch1 | close | 1 | 40 | 21.4 | 27.6 | 45,940 | 332 | 38.9 | 9 |
| Session | concurrency_disjoint | close | 2 | 400 | 1,968.3 | 3,020.7 | 1,134 | 101 | 29.3 | 32 |
| Session | pk_read | close | 1 | 200 | 4.9 | 8.8 | 172,399 | 83 | 8.6 | 5 |
| Session | pk_read | close | 1 | 200 | 5.0 | 11.8 | 161,930 | 83 | 8.6 | 5 |
| Session | scan_w12_p3_s10 | close | 1 | 40 | 382.7 | 388.8 | 2,570 | 1,437 | 285.6 | 157 |

## Engine stage time per operation (instrumented build)

Nanoseconds per operation spent in each instrumented phase, largest first, and the non-zero plan counters (which access paths and caches the statements used).

| layer | workload | variant | stages (ns/op) | plan counters |
|---|---|---|---|---|
| Transaction | pk_read | close | Overlay 354 |  |
| Transaction | pk_read | end_to_end | Overlay 690; PartitionSnapshot 261; ReadGateWait 30; CatalogPin 23 |  |
| RowStore | pk_read | close | Overlay 370 |  |
| RowStore | pk_read | end_to_end | Overlay 714; PartitionSnapshot 274; ReadGateWait 31; CatalogPin 24 |  |
| Physical | pk_read | close | Binding 10,942; Instantiation 1,546; Optimization 774; Overlay 550 |  |
| Physical | pk_read | end_to_end | Parse 16,640; Binding 16,130; Instantiation 2,144; Overlay 1,617; Optimization 1,092; PartitionSnapshot 502; ReadGateWait 30; CatalogPin 26 |  |
| Session | pk_read | close | PartitionSnapshot 632; CatalogPin 40; ReadGateWait 36 | simple_selects=200; point_scans=200; projected_row_decodes=200; program_executions=200 |
| Session | pk_read | end_to_end | PartitionSnapshot 268; ReadGateWait 30; CatalogPin 28 | simple_selects=200; point_scans=200; projected_row_decodes=200; parse_cache_hits=200; program_executions=200 |
| Wire | pk_read | close | Lowering 59,235; Parse 40,418; Binding 27,238; Sink 23,964; Instantiation 15,274; Overlay 3,378; PartitionSnapshot 1,441; ClientEncoding 945; Optimization 868; ReadGateWait 43; CatalogPin 23 |  |
| Wire | pk_read | end_to_end | Sink 126,210; Parse 101,048; Lowering 90,646; Binding 43,738; Instantiation 20,371; Overlay 11,762; PartitionSnapshot 6,443; ClientEncoding 1,777; Optimization 1,612; CatalogPin 272; ReadGateWait 222 |  |
| OrderedKv | write_chain | close | Sync 993,545 |  |
| Transaction | write_chain | close | Publication 954,284; Apply 954,101; Sync 936,218; QueueWait 6,286; PartitionSnapshot 2,803; Validation 2,660; Unlock 1,482; Completion 78; ReadGateWait 74; CatalogPin 40 |  |
| RowStore | write_chain | close | Publication 921,740; Apply 921,524; QueueWait 6,643; Overlay 4,138; Validation 2,809; PartitionSnapshot 2,044; Unlock 1,730; Completion 73; ReadGateWait 71; CatalogPin 36 |  |
| Session | write_chain | close | Publication 961,854; Apply 961,215; QueueWait 6,637; Overlay 4,081; Validation 2,604; PartitionSnapshot 1,986; Unlock 1,696; Completion 496; ReadGateWait 44; CatalogPin 40 |  |
| Session | write_chain | end_to_end | Publication 919,668; Apply 919,058; QueueWait 7,128; Overlay 4,806; Validation 2,709; PartitionSnapshot 1,844; Unlock 1,598; Completion 461; CatalogPin 46; ReadGateWait 41 | parse_cache_hits=200 |
| Wire | write_chain | close | Publication 1,024,464; Apply 1,023,787; Parse 64,732; Sink 50,626; Lowering 10,159; QueueWait 5,882; Overlay 4,471; Validation 3,356; Unlock 2,087; PartitionSnapshot 1,486; Completion 530; ReadGateWait 42; CatalogPin 32 |  |
| Wire | write_chain | end_to_end | Publication 1,084,920; Apply 1,084,000; Sink 157,100; Parse 138,263; Lowering 13,272; Overlay 13,109; QueueWait 7,454; PartitionSnapshot 6,456; Validation 5,230; Unlock 2,537; Completion 727; ReadGateWait 248; CatalogPin 230 |  |
| RowStore | scan_w12_p3_s10 | close | Overlay 288,972 |  |
| Physical | scan_w12_p3_s10 | close | Overlay 340,538; Binding 27,022; Instantiation 4,672; Optimization 1,145 |  |
| Session | scan_w12_p3_s10 | close | Overlay 336,885; Instantiation 3,845; PartitionSnapshot 675; ReadGateWait 68; CatalogPin 62 | generic_selects=40; full_scans=40; projected_row_decodes=80000; program_opens=40 |
| Wire | scan_w12_p3_s10 | close | Overlay 350,300; ClientEncoding 86,282; Sink 80,172; Parse 44,358; Instantiation 12,498 |  |
| RowStore | scan_g07_num_c_signed | close | Overlay 223,168 |  |
| Physical | scan_g07_num_c_signed | close | Overlay 394,230; Binding 23,210; Instantiation 3,580; Optimization 1,075 |  |
| Session | scan_g07_num_c_signed | close | Overlay 402,948; Instantiation 3,910; PartitionSnapshot 812; ReadGateWait 68; CatalogPin 55 | generic_selects=40; full_scans=40; projected_row_decodes=80000; program_opens=40 |
| OrderedKv | write_chain | close | Sync 952,288 |  |
| Transaction | write_chain | close | Publication 1,024,171; Apply 1,023,924; Sync 1,001,937; QueueWait 7,004; Validation 3,528; PartitionSnapshot 3,296; Unlock 1,861; Completion 138; ReadGateWait 64; CatalogPin 29 |  |
| RowStore | write_chain | close | Publication 961,612; Apply 961,340; QueueWait 6,838; Overlay 4,471; Validation 3,218; PartitionSnapshot 2,428; Unlock 1,914; Completion 108; ReadGateWait 78; CatalogPin 38 |  |
| Session | write_chain | close | Publication 931,132; Apply 930,479; QueueWait 7,124; Overlay 4,624; Validation 2,668; PartitionSnapshot 2,184; Unlock 1,834; Completion 504; CatalogPin 44; ReadGateWait 43 |  |
| Session | write_chain | end_to_end | Publication 920,152; Apply 919,542; QueueWait 6,922; Overlay 4,501; Validation 2,555; PartitionSnapshot 1,736; Unlock 1,658; Completion 468; CatalogPin 52; ReadGateWait 50 | parse_cache_hits=200 |
| Wire | write_chain | close | Publication 998,346; Apply 997,648; Parse 66,661; Sink 52,932; Lowering 10,248; QueueWait 6,036; Overlay 4,332; Validation 3,527; Unlock 1,787; PartitionSnapshot 1,604; Completion 540; ReadGateWait 44; CatalogPin 34 |  |
| Wire | write_chain | end_to_end | Publication 1,059,190; Apply 1,058,215; Sink 158,319; Parse 141,460; Lowering 14,232; Overlay 13,462; QueueWait 7,556; PartitionSnapshot 7,056; Validation 3,978; Unlock 2,355; Completion 800; CatalogPin 309; ReadGateWait 232 |  |
| Session | partition_scan_p10_touch1 | close | Instantiation 13,548; Overlay 3,772; PartitionSnapshot 525; ReadGateWait 52; CatalogPin 45 | generic_selects=40; full_scans=40; projected_row_decodes=200; partitions_pruned=360; program_opens=40 |
| Session | concurrency_disjoint | close | Publication 425,503; Apply 425,203; QueueWait 171,233; ReadGateWait 166,700; Overlay 2,074; Instantiation 1,681; PartitionSnapshot 1,150; Validation 850; Unlock 594; Completion 233; CatalogPin 40 |  |
| Session | pk_read | close | PartitionSnapshot 304; CatalogPin 40; ReadGateWait 29 | simple_selects=200; point_scans=200; projected_row_decodes=200; program_executions=200 |
| Session | pk_read | close | PartitionSnapshot 348; ReadGateWait 32; CatalogPin 31 | simple_selects=200; point_scans=200; projected_row_decodes=200; program_executions=200 |
| Session | scan_w12_p3_s10 | close | Overlay 329,712; Instantiation 3,740; PartitionSnapshot 610; ReadGateWait 65; CatalogPin 58 | generic_selects=40; full_scans=40; projected_row_decodes=80000; program_opens=40 |

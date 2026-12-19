# MySQL wire comparison

Baseline is db974965 with opensrv-mysql. The candidate uses the same engine
and the local mysqlwire adapter. The benchmark source is identical for both.
The baseline checkout had the candidate's bench/src/bin/wire_patterns.rs copied
into it to validate row values and emit checksums.

The counting run uses release wire_patterns, 100 warmup requests, and 1500
requests for point and write patterns, 500 for range_100, and 100 for
range_1000. Results include both client and server allocations. The final
buffer-reuse run was taken while other qualification work could be active.
Its latency values are indicative only. An earlier quiet-window comparison
preceded buffer reuse and is not evidence of final latency.

The six JSON files are DHAT heap profiles of 200 requests after 100 warmup
requests. Matching executable/PDB paths were used for both builds. The
server-sites.txt file is generated with bench/campaign3/wire_sites.py, using
its stack-based client attribution. Profiling timings are excluded. Counts
include engine, runtime and adapter allocations. Matching checksums are printed
by each run. Windows symbols lack source line information in these profiles.

To reproduce, build bench's wire_patterns in both checkouts with --release.
For the profiles add --features dhat-heap and keep each executable beside its
matching PDB. Run each pattern with --protocol mysql --pattern NAME --iters
200 --warmup 100 from a separate directory, then pass the resulting
dhat-heap.json and 200 to bench/campaign3/wire_sites.py.

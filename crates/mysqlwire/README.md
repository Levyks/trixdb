# MySQL wire measurements

Use the same database, query corpus, client, connection settings and release
profile on the opensrv baseline and the replacement. Run each on a quiet host
with alternating order and report median and p95 latency, throughput and
server allocations. Include text and prepared point reads, writes with
commit, 100-row and large result sets, and long parameters. Compare result
checksums and affected-row counts before accepting timing samples.

Protocol tests use independent literal packet bytes for framing, handshake,
error and OK responses, parameter bitmaps and cached types. Exercise truncated
inputs, sequence rollover, exact maximum payload termination, pipelined
commands, statement resets and long-data budgets. Run real clients over both
Tokio and futures-io transports. A skipped client or failed build is not a pass.

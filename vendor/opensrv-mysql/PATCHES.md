# Changes against opensrv-mysql 0.7.0

The unit tests, examples and integration tests are not copied.

- `write_ok_packet` and `write_eof_packet` send the warning count.
- `RowWriter::finish_with` ends a result set with the caller's status flags and
  warning count.
- `QueryResultWriter::start_with_status` passes the caller's status flags and
  warning count into the legacy column-definition EOF packet.
- `InitWriter::ok_with` answers `USE` with the caller's OK packet.
- The server advertises `CLIENT_FOUND_ROWS`.
- `AsyncMysqlShim::on_handshake` reports the negotiated client flags and the
  collation the client asked for.
- Errors are sent as an `ErrorCode`, a number with its SQLSTATE, because
  `ErrorKind` lists the numbers of older servers only.
- `Column` carries the collation and length its definition packet reports.
- `AsyncMysqlShim::status_response` supplies the OK packet for login, ping,
  `COM_FIELD_LIST` and unparsed commands.
- `flate2/rust_backend` is enabled directly so the vendored crate's
  `mysql_common` dependency does not require a C zlib backend at build time.
- `RowWriter::start` takes `self` without an unused `mut` binding.

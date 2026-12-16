# B8 qualification status and remaining environmental blockers (2026-12-16)

The Windows x86_64 and Linux x86_64 qualification paths and real vendor MySQL/Oracle JDBC comparisons have been run. Raw evidence is in [`evidence/b8-linux-vendor-evidence.txt`](evidence/b8-linux-vendor-evidence.txt). Remaining open items below are either genuinely unavailable on this host or outside the embedded bindings boundary / blocked on engine requests.

## Completed on this host

- **Windows x86_64** (host): native/release build, clean MSVC linking, `boltffi pack java --deny-skipped` through local shim, packaged Spring Boot two-JVM file reopen, external JAR DriverManager consumer, missing/mismatched native checks, full Maven suite (85 tests, 3 skipped), B7 Rust/Maven/Gradle.
- **Linux x86_64** (disposable Docker image from `eclipse-temurin:21-jdk-jammy` + `rust:1-bookworm`, clang 14.0.6, Maven 3.9.16):
  - unmodified `boltffi pack java --deny-skipped` succeeded on Linux (`Done in 386.5s`, `libtrixdb_ffi_jni.so`);
  - Rust FFI test 1 passed; B7 Rust 9+1 passed; full Maven suite `BUILD SUCCESS` with 85 tests, 0 failures, 3 skipped;
  - packaged Spring Boot app two independent JVM launches against one file-backed store and external JDBC JAR consumer both passed via `bindings/java/scripts/qualify-b8.sh`.
  - Note: Linux BoltFFI desktop linking requires `clang` in PATH; the minimal `rust:1-bookworm` image lacked it until `apt-get install clang`. System Debian Maven 3.8.7 failed only on `trixdb-migrations-example` because `exec-maven-plugin:3.7.0` requires Maven >= 3.9.0; downloading Maven 3.9.16 resolved it.
- **Real vendor MySQL**: disposable `mysql:8.4` container (MySQL 8.4.13 Community Server, `mysql` client 8.4.13) with Connector/J 8.4.0 compared through the same JDBC workflow as embedded TrixDB MySQL. Typed rows, transactions, and batch counts matched; bound `LIMIT ?` succeeded on vendor (`ok rows=1`) while TrixDB fails with engine request #3 (`type mismatch: LIMIT must be a non-negative integer`); `SELECT DATABASE()` returned `trixdb_compare` on vendor vs `null` on TrixDB; product identity is `MySQL/8.4.13` vs `TrixDB/0.1.0`.
- **Real vendor Oracle**: disposable `gvenzl/oracle-free:23-slim-faststart` container (Oracle AI Database 26ai Free 23.26.4.0.0, `sqlplus`) with OJDBC 23.5.0.24.07 compared through the same JDBC workflow as embedded TrixDB Oracle. Typed rows, transactions, and batch counts matched; bound `FETCH FIRST ? ROWS ONLY` succeeded on vendor (`ok rows=1`) while TrixDB fails with engine request #3 (`type mismatch: FETCH FIRST must be a non-negative integer`); current schema expression returned `SYSTEM` on vendor vs `DEFAULT` on embedded TrixDB; product identity is the Oracle banner vs `TrixDB/0.1.0`.
- Disposable containers/network/volume and temporary archives were removed after the run; no existing container was touched.

## Remaining blockers/open gates

- **macOS host**: no macOS machine/toolchain was available on this Windows host. Apple Clang/loader behavior for the packaged JNI library remains unqualified; do not claim macOS from Linux+Windows evidence.
- **Upstream BoltFFI issue #1116**: Windows MSVC `boltffi pack java --deny-skipped` still fails directly until the upstream tool drops `/WHOLEARCHIVE`; the local `boltffi-pack-clean.ps1` shim (`msvc-cl-shim.c`) makes the unmodified pack command succeed without `/FORCE:MULTIPLE` (see `evidence/b6-boltffi-pack-clean.txt`). Linux unmodified pack succeeds directly. Remove the shim once a fixed BoltFFI release is pinned.
- **Engine requests #2–#5**: portable image import/export contract (#2, blocks B7 image creation/consumption and cross-host image exchange), bound pagination (#3, confirmed by both real vendor comparisons), Oracle identity generation (#4), and chunked LOB streaming (#5, reproducer in `b2-chunked-lob/`). No second image format or literal/alternative SQL substitution is used.
- **TrixDB network-listener/vendor-wire matrix**: these comparisons exercised embedded TrixDB JDBC against real vendor servers/clients with equivalent SQL. The separate TrixDB network MySQL/TNS listener tests (engine/server scope) were not rerun in this bindings campaign; record any future release matrix separately.
- **Engine endurance/release stress** remains owned by the engine release team and was not run (explicitly out of scope for bindings).

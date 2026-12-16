# B8 environmental qualification blockers (2026-12-16)

The integrated B8 checks below passed on the available Windows x86_64 host. The remaining platform/vendor matrix entries are blocked by host/tool availability, not by binding code; record these observations when rerunning on another host.

## Evidence from the available host

- Host: `Microsoft Windows NT 10.0.26300.0`, x86_64.
- Java/Maven/Rust/BoltFFI available through the prepared developer environment: JDK 21.0.11 Temurin, Maven 3.9.16, rustc/cargo 1.98.0, BoltFFI 0.32.1.
- External packaged consumer qualification: `bindings/java/scripts/qualify-b8.ps1` runs the repackaged Spring Boot application twice from independent JVMs against one file-backed store (`jdbc:trixdb:file:...`) and verifies `qualification-app=ok rows=3` both times with no Hikari eviction, then runs `qualify-native.ps1` (packaged native JAR loading, missing native library, ABI mismatch, external `DriverManager` JAR consumer).

## Linux/macOS qualification blocker

Commands attempted on this host:

```text
Get-Command wsl -> C:\Windows\system32\wsl.exe
wsl -d Debian -- bash -lc 'which java rustc cargo mvn || true'
  Linux ... x86_64
  (no java, rustc, cargo or mvn output; java: command not found)
Get-Command mysql -> missing
Get-Command sqlplus -> missing
Get-Command psql -> missing
docker info --format '{{.ServerVersion}}' -> 29.8.0 (Docker Desktop available)
docker images --format '{{.Repository}}:{{.Tag}}' -> local application images only
```

The Debian WSL distribution has no JDK/Rust/Maven toolchain, and the local Docker image cache contains no JDK/Rust/Linux build image for this campaign. No Linux/macOS host or Linux JDK 21 + Rust + Maven toolchain was allocated, so cross-platform native packaging, Linux/macOS loading, clean-host classloader extraction and platform-specific fixture exchange remain unqualified. Do not claim those platforms from the Windows run.

To close this gate on a Linux host: run `bindings/java/scripts/build-native.ps1` equivalent with the platform C toolchain (or a portable shell implementation of the same `boltffi generate java --deny-skipped` + staticlib/ordinary archive link flow), `mvn test -DfailIfNoTests=false` in `bindings/java`, and external packaged Spring Boot/JAR consumer checks from a clean working directory. On macOS repeat with Apple Clang; BoltFFI does not use MSVC `/WHOLEARCHIVE` there, so no equivalent import-descriptor workaround should be assumed.

## Real vendor MySQL/Oracle client blocker

- No `mysql` or `sqlplus` executable is installed on this host, and no disposable vendor MySQL/Oracle server instance or JDBC vendor driver JAR was allocated for this campaign.
- `review/release`/`QUALIFICATION.md` requires an owned disposable server with verified server identity and an actual absolute JDBC driver JAR; a tag or an unrelated existing container must not be used.
- Therefore the B8 real vendor-server/client comparison matrix (live MySQL 8.x / Oracle reference observations, vendor wire-driver metadata/diagnostics/LOB streaming) remains explicitly open. The Windows qualification instead compares the embedded JDBC/FFI paths with the direct public Rust facade on the same workload and records the vendor-client gap here and in `BINDINGS.md`.

## Portable image exchange blocker

Engine request #2 (public portable image import/export/validation contract) remains open. B7 build inputs, fingerprints, resource packaging and Rust/Maven/Gradle tooling pass, but no engine image is emitted/consumed and cross-host image exchange cannot be run without inventing a second format. See `BINDINGS.md` and `bindings/requests/b2-chunked-lob/README.md` (request #5) / engine request table.

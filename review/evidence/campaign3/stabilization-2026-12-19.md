# Stabilization on Windows, 2026-12-19

Base 017193b8, tnswire 4ec411c2e53f840b3caa36dd949d8ea02e515e62. All runs used the isolated worktree and disposable databases.

- Workspace Rust tests passed with `--locked --workspace --features trixdb-sql/test-support` (986 SQL integration tests). After the janitor wait change, the nine c4_sweep tests passed again individually within the parallel test harness.
- Historical sweep failures remain unproven. The original panic locations identify the retention count and the reclaimed count. The default janitor waits 60 seconds, exceeding the recorded 13-second integration run. Manual maintenance tests now disable the janitor, and a barrier test checks overlapping sweep retries. The janitor now tolerates spurious condition-variable wakeups.
- Graph check passed with zero violations. CI run 50500405283 had six violations, resolved by mapping engine-owned modules and routing protocol types through the engine.
- JDK 21 native build and Maven reactor package passed. The first reactor exposed a concurrent Flyway initialization race in schema emptiness detection; the coordination table is now excluded. The focused concurrent migration test passed three further runs for both dialects. The packaged Spring Boot application passed two independent launches against the same file.
- The native build emitted the existing MSVC LNK4098 warning. Linux and live vendor comparisons were not run in this checkpoint.

Commands from the repository root, with JDK 21 and Maven on PATH:

```sh
python -B review/roadmap/check.py root 1800 test --locked --workspace --features trixdb-sql/test-support
python -B review/roadmap/check.py root 1800 test --locked -p trixdb-sql --features test-support --test integration c4_sweep
python -B review/roadmap/graph.py check
# Set JAVA_HOME to JDK 21. Route the script's cargo invocation through check.py.
# PowerShell function cargo { python -B review/roadmap/check.py root 1800 @args }
# ./bindings/java/scripts/build-native.ps1
mvn -f bindings/java/pom.xml package
# PowerShell: ./bindings/java/scripts/qualify-b8.ps1
```

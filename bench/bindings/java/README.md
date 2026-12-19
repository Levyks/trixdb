# Embedded JDBC comparison

Requires JDK 21 and Maven. Build and install the matching production JDBC and
native artifacts first. The standalone project pins Xerial SQLite JDBC and
does not add dependencies to the production reactor.

From this directory:

```sh
mvn -q package dependency:build-classpath -Dmdep.outputFile=target/classpath
```

Launch one JVM per engine, mode, workload and trial. Set the classpath to
`target/classes` plus the contents of `target/classpath` using the platform
classpath separator. Configure the native library location according to the
production native artifact instructions.

```sh
java -cp "<classpath>" io.trixdb.benchpair.Main --engine trixdb --mode file --path <unused-absolute-path> --workload point --warmup 3000 --iterations 20000
```

Engines are `trixdb` and `sqlite`, modes are `memory` and `file`, and workloads
are `point`, `range100`, `update_commit` and `batch100`. File mode requires an
unused absolute path in an owned disposable directory. The harness leaves
files for inspection. It prints one JSON record only after validation succeeds
and exits nonzero on failure. Redirect diagnostics from stderr separately.

The harness seeds 10,000 rows in one transaction, reuses prepared statements,
and consumes all results. Writes commit once per operation, with 100 individual
updates per transaction for `batch100`. File SQLite uses verified WAL and FULL
synchronization, and TrixDB requests immediate durability. Warmup changes are
included in the independent final-state check. File databases are reopened
and checked. Timing includes parameter binding, execution, result consumption
and commit where applicable. Setup, model computation and validation are
excluded. Percentiles use nearest rank over individual operation times.

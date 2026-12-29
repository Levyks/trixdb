# Network application checks

Requires JDK 21, Maven 3 and the disposable `crud_fixture` executable from the network test checkout. The runner starts a fresh fixture per dialect and closes its stdin on exit. It uses only loopback and the fixture's synthetic SCOTT account.

```powershell
mvn -f review/net-appchecks/pom.xml compile dependency:build-classpath -Dmdep.outputFile=classpath.txt
./review/net-appchecks/run.ps1 -Fixture C:/absolute/path/to/crud_fixture.exe
./review/net-appchecks/run.ps1 -Fixture C:/absolute/path/to/crud_fixture.exe -Mode baseline
```

The default runs Flyway 10.20.1 initial migration and incremental upgrade, checks the no-op and history, then runs Hibernate ORM 6.6.8.Final CRUD. Baseline mode creates an existing schema and uses Flyway's baseline command before upgrading. The JDBC drivers are Connector/J 9.1.0 and ojdbc11 23.5.0.24.07. The `orm-only` mode isolates ORM diagnostics using JDBC-created tables. These checks use assigned identifiers and do not cover generated identifiers or production connection pools.

## Observed results

On Windows with the integrated network fixture at `f2aa5c79`, both commands passed for MySQL and Oracle. The default run applied V1 and V2, verified the retained row and history, validated and repeated the migration, and exercised Hibernate inserts, joined reads, bound filtering, pagination, updates, deletes and rollback. Baseline mode also recorded an existing schema at version 1 before applying V2. Flyway 10.20.1 warns that MySQL 8.4 exceeds its tested 8.1 support. The fixture uses an in-memory database and loopback sockets. These checks do not establish durability across restarts.

## Protocol regressions

The paired wire revision is `03e19f5568592bf326466c703bd290f4b7ef4cfe`. Run with JDK 21 and the ojdbc11 jar supplied in `TRIXDB_OJDBC_JAR`.

```powershell
python -B review/roadmap/check.py root 1800 test --locked -p trixdb --features tns,mysql --test network_jdbc --test network_procedure --test both_listeners --test network_oracle_thin
python -B review/roadmap/check.py root 1800 test --locked -p trixdb-sql --features test-support --test integration mysql_named_locks
python -B review/roadmap/check.py wire 1800 test --locked --lib
```

JDBC exercises 100,000 UTF-16 code units and 100,000 bytes through temporary LOBs, streams and direct binds, checks exact values, updates and nulls, and interleaves cached updates with queries. The procedure probe checks OUT values, rollback, duplicate rejection and recovery using a reused callable statement. MySQL uses mysql_async prepared parameters with 100,000 bytes and Unicode text, verifies exact values and null updates, and checks procedure OUT session variables, rollback and duplicate rejection. MySQL streaming via a separate driver and Oracle OCI/ODP.NET LOB writes remain outside these checks.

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

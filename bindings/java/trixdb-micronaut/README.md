# TrixDB for Micronaut 5

Use Java 25 and add `com.levyks:trixdb-micronaut:0.2.0-rc.1` alongside a Micronaut
datasource provider such as `io.micronaut.sql:micronaut-jdbc-hikari`.
The module brings in TrixDB JDBC, its native libraries, the Flyway 12.11
plugin and Micronaut Flyway. Put versioned SQL in `src/main/resources/db/migration`.

```yaml
datasources:
  default:
    url: "jdbc:trixdb:mem:simulator?dialect=mysql"
    driver-class-name: io.trixdb.jdbc.TrixDriver
flyway:
  datasources:
    default:
      enabled: true
trixdb:
  listeners:
    oracle:
      enabled: true
      host: 127.0.0.1
      port: 1521
      service-name: TRIXDB
      timestamps-as-date: false
    mysql:
      enabled: false
```

The embedded handle uses the same registry as the default pool. For durable
storage use a URL such as `jdbc:trixdb:file:simulator.redb?dialect=mysql`.
Give each independent test context a unique memory name. Anonymous `mem:`
URLs cannot share data and are rejected. Other datasource names are ignored.

Inject `io.trixdb.jdbc.TrixEmbeddedDatabase` for administrative operations and
`io.trixdb.micronaut.TrixListeners` for the optional servers. Both protocols
default to disabled. When enabled they default to loopback and an ephemeral
port, available via e.g. `listeners.oracle().orElseThrow().localAddress()`.
The default pool's synchronous Flyway migrations complete before either
socket opens. Without Flyway enabled, servers start when the pool is ready.
Create the catalog users needed by network clients in your migrations.
The context closes its servers and releases its database handle on shutdown.

Outside Micronaut, use `try (var db = TrixEmbeddedDatabase.open(jdbcUrl))`
to keep a database alive across pool connection turnover. Closing this
handle leaves other registry clients alive. Use only trusted URLs for
administrative access.

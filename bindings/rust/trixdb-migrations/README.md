# trixdb-migrations

Deterministic fingerprinting and classpath resource packaging for TrixDB SQL
migration inputs (B7 build-tool slice).

This standalone Cargo workspace does **not** depend on the `trixdb` engine
crate or on `tnswire`, so it builds without the sibling wire checkout and
without a compiled database. It also does **not** define or emit a portable
database image format.

## B7 scope and open engine blocker

The public engine portable image contract is owned by storage and is not
available yet. The following B7 items remain explicitly blocked and are not
simulated here:

- creating/importing `.trix` images or schema-only/schema-with-data exports;
- image round trips, SQL equivalence against restored images, migration
  history embedding, cold-start or mapped-image comparisons;
- consuming a prebuilt image from Rust `build.rs` or Java.

What this crate provides now is the reproducible input/provenance layer:
canonical SHA-256 fingerprints, stale/tamper rejection, staged classpath
migration resources, a JDK-only Java loader, and Rust/Maven/Gradle build
integrations. A packaged manifest never claims that any migration was applied
or that an engine image exists; it only describes the exact migration, seed,
configuration, dialect and format-dependency inputs used by a future image
builder.

## Canonical manifest

The manifest is UTF-8 JSON in fixed field order, two-space indentation and one
trailing `\n` (`Manifest::to_canonical_bytes`). It contains:

- `schema`: `"trixdb-migrations-manifest"`, `schemaVersion`: `1`;
- `dialect`: `"mysql"` or `"oracle"`;
- `config`: `key`/`value` entries sorted by key (resolved by the caller);
- `formatDependencies`: `id`/`version` entries sorted by id (and versions
  supplied by the caller, for example `trixdb.manifest=1`);
- `migrations`: ordered entries with normalized `path`, byte `size` and
  lowercase `sha256`;
- `seeds`: ordered entries with normalized `path`, byte `size` and `sha256`;
- `digests`: `dialect`, `config`, `formatDependencies`, `migrations`, `seeds`;
- `fingerprint`: SHA-256 over the schema/version and all component digests.

Component hashes are domain-separated SHA-256 over length-prefixed fields.
The exact encoding is shared with
`bindings/java/trixdb-migrations/src/main/java/io/trixdb/migrations/MigrationResourceLoader.java`
and covered by a committed cross-language fixture
(`bindings/java/trixdb-migrations/src/test/resources/io/trixdb/migrations/fixture/manifest.json`).
The loader recomputes every component digest and the overall fingerprint, so
editing manifest metadata without regenerating breaks validation.

### Ordering and validation rules

- **Migration files:** recursive `.sql` files under `--migrations-dir`.
  Flyway-style names `V<version>__<description>.sql` (for example
  `V1.2__orders.sql`, `V2_1__index.sql`) are ordered by numeric version
  segments (`1.2` before `1.10` before `2`). Versions compare with leading
  zeros and trailing zero segments normalized, so `V1`, `V01` and `V1.0` (or
  `V1.2` and `V1_2`) conflict and fail with a duplicate-version error. Other
  `.sql` names are unversioned, sorted by normalized path after versioned
  files. A file that starts with `V<digit>`/`V_`/`V.` must follow the version
  syntax or it is rejected.
- **Seeds:** recursive files under each `--seed-dir` (staged under
  `seeds/<relative-path>`) plus individual `--seed` files (staged under
  `seeds/<filename>`). Duplicate staged seed paths fail.
- **Paths:** normalized to `/` relative paths; absolute paths, drive/colon
  prefixes, backslashes, empty components, `.`/`..`, symlinks and control
  characters are rejected. The resource root has the same validation.
- **Config:** CLI `--config-file` is a simple UTF-8 `key=value` file (blank
  lines and `#` comments ignored, key/value trimmed, no interpolation);
  files are read in order, then `--config key=value` entries override in
  order. Control characters are rejected. The Rust API accepts an already
  resolved `BTreeMap`.
- **Determinism:** identical normalized inputs produce identical manifest
  bytes regardless of filesystem enumeration or map insertion order. No
  timestamps, hostnames or absolute build paths are written.

## CLI

```sh
# Fingerprint and print canonical JSON (or --output manifest.json)
cargo run --manifest-path bindings/rust/trixdb-migrations/Cargo.toml -- \
  fingerprint --migrations-dir db/migrations --dialect mysql \
  --seed-dir db/seeds --config-file db/migration.properties \
  --config app.name=orders --format-dep trixdb.manifest=1

# Stage manifest and files under <output-dir>/<root>/ (default root trixdb/migrations)
cargo run --manifest-path bindings/rust/trixdb-migrations/Cargo.toml -- \
  package --migrations-dir db/migrations --dialect mysql \
  --seed-dir db/seeds --config-file db/migration.properties \
  --format-dep trixdb.manifest=1 \
  --output-dir target/generated-resources --root trixdb/migrations

# Reject stale inputs against an existing manifest
cargo run --manifest-path bindings/rust/trixdb-migrations/Cargo.toml -- \
  verify --manifest target/generated-resources/trixdb/migrations/manifest.json \
  --migrations-dir db/migrations --dialect mysql --seed-dir db/seeds \
  --config-file db/migration.properties --format-dep trixdb.manifest=1

# Reject missing/tampered/extra staged resources against the packaged manifest
cargo run --manifest-path bindings/rust/trixdb-migrations/Cargo.toml -- \
  verify --package-dir target/generated-resources/trixdb/migrations
```

All failures exit non-zero with `error: ...`. Stale fingerprints list what
changed (dialect, config, format dependencies, migration order/files, seeds).
Packaging replaces only the target resource root after staging the complete
new tree in a sibling directory.

## Rust library and `build.rs`

`MigrationInputs` carries the migration directory, dialect, seed dirs/files,
resolved config map, format dependency map and optional watch paths (for
example config files). Public functions include `fingerprint`,
`fingerprint_bytes`, `package`, `verify_manifest`, `verify_package_dir`,
`parse_manifest_bytes` and `validate_logical_path`.

For build scripts use `trixdb_migrations::build_script`:

```rust
use std::env;
use std::path::PathBuf;
use trixdb_migrations::{Dialect, MigrationInputs};
use trixdb_migrations::build_script::package_for_build_script;

fn main() {
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let inputs = MigrationInputs::new(dir.join("migrations"), Dialect::Mysql)
        .with_seed_dir(dir.join("seeds"))
        .with_config("app.name", "orders")
        .with_format_dependency("trixdb.manifest", "1")
        .with_watch_path(dir.join("migration.properties"));
    package_for_build_script(&inputs, &out, "trixdb/migrations").unwrap();
}
```

`package_for_build_script` prints `cargo:rerun-if-changed=` for the migration
tree, seed trees/files and explicit watch paths, then stages resources under
`$OUT_DIR/trixdb/migrations/`. The workspace member
`tests/consumer` is a real consuming crate whose `build.rs` runs this helper
and whose test compiles resources in with `include_str!`. Run:

```sh
cargo test --locked --workspace --manifest-path bindings/rust/trixdb-migrations/Cargo.toml
```

## Java classpath loader

Module `bindings/java/trixdb-migrations` (JDK 21, no runtime dependencies; not
added to `trixdb-jdbc`) exposes:

- `MigrationResourceLoader.load(classLoader[, resourceRoot[, MigrationLimits]])`
- `LoadedMigrationResources` with dialect, config, format dependencies, ordered
  migrations/seeds and digests/fingerprint;
- `PackagedMigration.readAllBytes(int maxBytes)` and
  `PackagedMigration.copyTo(OutputStream, long maxBytes)` with size/read bounds
  and revalidation; `openStream()` for caller-managed streaming.

Loading bounds the manifest size, total file count, per-resource size and
total declared size before opening resources. It validates the JSON shape
(strict keys/types, duplicate-key rejection, sorted config/deps, safe paths),
recomputes all digests and the fingerprint, then streams every resource once
to verify exact size and SHA-256. Missing, truncated, extended, modified or
unlisted-shape/tampered manifests fail with `MigrationResourceException`
(subclass of `IOException`). It never decodes an engine image.

## Maven example

Module `bindings/java/trixdb-migrations-example` binds
`org.codehaus.mojo:exec-maven-plugin:3.7.0` to `generate-resources` and runs
`cargo run --locked --manifest-path ... -- package ...` into
`target/generated-resources`, which Maven copies to `target/classes`. Its
JUnit test loads the generated classpath resources through the loader and
compares them with the source files.

```sh
cd bindings/java
mvn -o -pl trixdb-migrations,trixdb-migrations-example -am clean test
```

Verified with Maven 3.9.16 and JDK 25 (compiler release 21). Cargo must be on
`PATH` because the example invokes the Rust CLI as the host builder.

## Gradle example

`bindings/gradle/trixdb-migrations-example` is a standalone Gradle Java build:
`packageMigrationResources` (an `Exec` task with tracked input dirs/files,
Cargo tool sources/lockfile and output dir) runs the same CLI during
`processResources`; `verifyMigrationResources` runs a `JavaExec` main against
the built JAR to load and validate the packaged classpath resources.

```sh
gradle -p bindings/gradle/trixdb-migrations-example clean build
```

Verified with Gradle 9.9.3 (JDK 25) and Gradle 8.14.3 (JDK 21) offline.

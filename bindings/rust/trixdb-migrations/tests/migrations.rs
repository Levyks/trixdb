use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use trixdb_migrations::build_script::{package_for_build_script, rerun_directives};
use trixdb_migrations::{
    Dialect, Error, MANIFEST_SCHEMA, MigrationInputs, fingerprint, fingerprint_bytes, package,
    parse_manifest_bytes, validate_logical_path, verify_manifest, verify_package_dir,
};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "trixdb-migrations-tests-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        let unique = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = base.join(format!("{label}-{unique}"));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = self.path.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&path, content).expect("write fixture file");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn base_inputs(temp: &TempDir) -> MigrationInputs {
    temp.write(
        "migrations/V001__init.sql",
        "CREATE TABLE t (id INT PRIMARY KEY);\n",
    );
    temp.write(
        "migrations/V002__index.sql",
        "CREATE INDEX t_id ON t (id);\n",
    );
    temp.write("seeds/seed.sql", "INSERT INTO t (id) VALUES (1);\n");
    MigrationInputs::new(temp.path().join("migrations"), Dialect::Mysql)
        .with_seed_dir(temp.path().join("seeds"))
        .with_config("app.name", "orders")
        .with_config("schema", "s")
        .with_format_dependency("trixdb.manifest", "1")
}

fn fixture_inputs() -> MigrationInputs {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fixture = crate_dir
        .join("../../java/trixdb-migrations/src/test/resources/io/trixdb/migrations/fixture");
    MigrationInputs::new(fixture.join("migrations"), Dialect::Mysql)
        .with_seed_dir(fixture.join("seeds"))
        .with_config("app.name", "orders")
        .with_config("schema", "orders_fixture")
        .with_format_dependency("trixdb.manifest", "1")
}

fn words(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn canonical_bytes_and_known_file_hash_are_deterministic() {
    let temp_a = TempDir::new("det-a");
    temp_a.write("seeds/seed.sql", "seed\n");
    temp_a.write("migrations/V001__abc.sql", "abc");
    let inputs_a = MigrationInputs::new(temp_a.path().join("migrations"), Dialect::Mysql)
        .with_seed_dir(temp_a.path().join("seeds"))
        .with_config("z.key", "last")
        .with_config("a.key", "first")
        .with_format_dependency("fmt.b", "2")
        .with_format_dependency("fmt.a", "1");

    let first = fingerprint_bytes(&inputs_a).expect("fingerprint a");
    let second = fingerprint_bytes(&inputs_a).expect("fingerprint again");
    assert_eq!(
        first, second,
        "identical inputs produce identical manifest bytes"
    );

    let temp_b = TempDir::new("det-b");
    // Create files in the opposite order to prove filesystem enumeration order
    // does not affect the canonical manifest.
    temp_b.write("seeds/seed.sql", "seed\n");
    temp_b.write("migrations/V001__abc.sql", "abc");
    let inputs_b = MigrationInputs::new(temp_b.path().join("migrations"), Dialect::Mysql)
        .with_seed_dir(temp_b.path().join("seeds"))
        .with_config("a.key", "first")
        .with_config("z.key", "last")
        .with_format_dependency("fmt.a", "1")
        .with_format_dependency("fmt.b", "2");
    assert_eq!(first, fingerprint_bytes(&inputs_b).expect("fingerprint b"));

    let manifest = parse_manifest_bytes(&first).expect("canonical manifest parses");
    assert_eq!(manifest.schema, MANIFEST_SCHEMA);
    assert_eq!(manifest.migrations.len(), 1);
    assert_eq!(manifest.migrations[0].path, "migrations/V001__abc.sql");
    assert_eq!(manifest.migrations[0].size, 3);
    assert_eq!(
        manifest.migrations[0].sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(manifest.config[0].key, "a.key");
    assert_eq!(manifest.config[1].key, "z.key");
    assert_eq!(manifest.format_dependencies[0].id, "fmt.a");
    assert_eq!(manifest.format_dependencies[1].id, "fmt.b");
    assert!(words(&first).contains("\"schema\": \"trixdb-migrations-manifest\""));
    assert!(first.ends_with(b"}\n"), "single canonical trailing newline");

    let out_a = temp_a.path().join("out-a");
    let out_b = temp_b.path().join("out-b");
    let packaged_a = package(&inputs_a, &out_a, "trixdb/migrations").expect("package a");
    let packaged_b = package(&inputs_b, &out_b, "trixdb/migrations").expect("package b");
    assert_eq!(packaged_a, packaged_b);
    let bytes_a = fs::read(out_a.join("trixdb/migrations/manifest.json")).expect("manifest a");
    let bytes_b = fs::read(out_b.join("trixdb/migrations/manifest.json")).expect("manifest b");
    assert_eq!(bytes_a, bytes_b);
    assert_eq!(
        fs::read(out_a.join("trixdb/migrations/migrations/V001__abc.sql")).expect("file a"),
        b"abc"
    );
    assert_eq!(
        fs::read(out_a.join("trixdb/migrations/seeds/seed.sql")).expect("seed a"),
        b"seed\n"
    );
    verify_package_dir(&out_a.join("trixdb/migrations")).expect("packaged tree verifies");
}

#[test]
fn orders_migrations_by_version_and_rejects_duplicate_conflicts() {
    let temp = TempDir::new("order");
    temp.write("migrations/V10__ten.sql", "select 10;\n");
    temp.write("migrations/V2__two.sql", "select 2;\n");
    temp.write("migrations/V1.10__one_ten.sql", "select 110;\n");
    temp.write("migrations/V1.2__one_two.sql", "select 12;\n");
    temp.write("migrations/b_plain.sql", "select 'b';\n");
    temp.write("migrations/a_plain.sql", "select 'a';\n");
    temp.write("migrations/notes.txt", "ignored\n");
    let inputs = MigrationInputs::new(temp.path().join("migrations"), Dialect::Oracle);
    let manifest = fingerprint(&inputs).expect("fingerprint ordered migrations");
    let paths: Vec<&str> = manifest
        .migrations
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert_eq!(
        paths,
        vec![
            "migrations/V1.2__one_two.sql",
            "migrations/V1.10__one_ten.sql",
            "migrations/V2__two.sql",
            "migrations/V10__ten.sql",
            "migrations/a_plain.sql",
            "migrations/b_plain.sql",
        ]
    );

    // Normalized duplicate versions conflict across punctuation, leading zeros
    // and trailing zero components.
    for (first, second) in [
        ("V1__a.sql", "V01__b.sql"),
        ("V1.2__a.sql", "V1_2__b.sql"),
        ("V1.0__a.sql", "V1__b.sql"),
        ("V1.2.0__a.sql", "V001.02__b.sql"),
    ] {
        let conflict = TempDir::new("conflict");
        conflict.write(&format!("migrations/{first}"), "select 1;\n");
        conflict.write(&format!("migrations/{second}"), "select 2;\n");
        let inputs = MigrationInputs::new(conflict.path().join("migrations"), Dialect::Mysql);
        let error = fingerprint(&inputs).expect_err("duplicate version must fail");
        assert!(
            matches!(error, Error::DuplicateVersion { .. }),
            "expected duplicate version, got {error:?}"
        );
        let text = error.to_string();
        assert!(text.contains("duplicate migration version"), "{text}");
        assert!(text.contains(first), "{text}");
        assert!(text.contains(second), "{text}");
    }

    for bad_name in [
        "V1.sql",
        "V__init.sql",
        "V1..2__x.sql",
        "V1.x__x.sql",
        "V1__.sql",
    ] {
        let bad = TempDir::new("bad-version");
        bad.write(&format!("migrations/{bad_name}"), "select 1;\n");
        let inputs = MigrationInputs::new(bad.path().join("migrations"), Dialect::Mysql);
        assert!(
            fingerprint(&inputs).is_err(),
            "{bad_name} should be rejected"
        );
    }

    let empty = TempDir::new("empty");
    fs::create_dir_all(empty.path().join("migrations")).expect("create migrations dir");
    let inputs = MigrationInputs::new(empty.path().join("migrations"), Dialect::Mysql);
    assert!(
        fingerprint(&inputs).is_err(),
        "empty migrations directory rejected"
    );
}

#[test]
fn path_validation_rejects_escapes_and_root_escapes() {
    for invalid in [
        "",
        "../x.sql",
        "a/../b.sql",
        "/absolute.sql",
        "a//b.sql",
        "a/",
        "C:/drive.sql",
        "C:drive.sql",
        "a\\b.sql",
        "a/\u{1b}.sql",
        "a/\u{7f}.sql",
    ] {
        assert!(
            validate_logical_path(invalid).is_err(),
            "{invalid:?} must be rejected"
        );
    }
    validate_logical_path("migrations/V001__init.sql").expect("safe path accepted");

    let temp = TempDir::new("roots");
    temp.write("migrations/V001__init.sql", "select 1;\n");
    let inputs = MigrationInputs::new(temp.path().join("migrations"), Dialect::Mysql);
    for bad_root in ["../outside", "/abs", "a/../../b", "C:/root", "a\\b"] {
        let error = package(&inputs, &temp.path().join("out"), bad_root)
            .expect_err("unsafe resource root must fail");
        assert!(
            matches!(error, Error::InvalidPath(_)),
            "root {bad_root:?}: {error:?}"
        );
    }
    assert!(!temp.path().join("outside").exists());

    // Duplicate seed basenames from explicit seed files are rejected rather
    // than silently overwriting each other.
    temp.write("seed-a/seed.sql", "select 'a';\n");
    temp.write("seed-b/seed.sql", "select 'b';\n");
    let mut duplicate_seed = MigrationInputs::new(temp.path().join("migrations"), Dialect::Mysql);
    duplicate_seed.seed_files = vec![
        temp.path().join("seed-a/seed.sql"),
        temp.path().join("seed-b/seed.sql"),
    ];
    let error = fingerprint(&duplicate_seed).expect_err("duplicate seed basename");
    assert!(matches!(error, Error::DuplicateSeed { .. }), "{error:?}");

    // A manifest that tries to escape the resource root fails validation even
    // before any file is opened.
    let mut manifest = fingerprint(&inputs).expect("manifest");
    manifest.migrations[0].path = "migrations/../escape.sql".to_string();
    let error = manifest.validate().expect_err("escape path in manifest");
    assert!(
        matches!(error, Error::InvalidPath(_) | Error::InvalidManifest(_)),
        "{error:?}"
    );
}

#[test]
fn component_changes_change_digests_and_fingerprint() {
    let baseline_temp = TempDir::new("baseline");
    let baseline = fingerprint(&base_inputs(&baseline_temp)).expect("baseline");

    let changed_content = TempDir::new("content");
    let mut inputs = base_inputs(&changed_content);
    inputs.migrations_dir = changed_content.path().join("migrations");
    changed_content.write(
        "migrations/V001__init.sql",
        "CREATE TABLE t (id BIGINT PRIMARY KEY);\n",
    );
    let content_manifest = fingerprint(&inputs).expect("content change");
    assert_ne!(baseline.fingerprint, content_manifest.fingerprint);
    assert_ne!(
        baseline.digests.migrations,
        content_manifest.digests.migrations
    );
    assert_eq!(baseline.digests.seeds, content_manifest.digests.seeds);
    assert_eq!(baseline.digests.config, content_manifest.digests.config);

    let config = TempDir::new("config");
    let mut inputs = base_inputs(&config);
    inputs
        .config
        .insert("app.name".to_string(), "changed".to_string());
    let config_manifest = fingerprint(&inputs).expect("config change");
    assert_ne!(baseline.fingerprint, config_manifest.fingerprint);
    assert_ne!(baseline.digests.config, config_manifest.digests.config);
    assert_eq!(
        baseline.digests.migrations,
        config_manifest.digests.migrations
    );

    let config_extra = TempDir::new("config-extra");
    let mut inputs = base_inputs(&config_extra);
    inputs.config.insert("extra".to_string(), "1".to_string());
    let extra_manifest = fingerprint(&inputs).expect("config extra");
    assert_ne!(baseline.digests.config, extra_manifest.digests.config);

    let dialect = TempDir::new("dialect");
    let mut inputs = base_inputs(&dialect);
    inputs.dialect = Dialect::Oracle;
    let dialect_manifest = fingerprint(&inputs).expect("dialect change");
    assert_ne!(baseline.fingerprint, dialect_manifest.fingerprint);
    assert_ne!(baseline.digests.dialect, dialect_manifest.digests.dialect);
    assert_eq!(baseline.digests.config, dialect_manifest.digests.config);

    let seed_temp = TempDir::new("seed");
    let inputs = base_inputs(&seed_temp);
    seed_temp.write("seeds/seed.sql", "INSERT INTO t (id) VALUES (2);\n");
    let seed_manifest = fingerprint(&inputs).expect("seed change");
    assert_ne!(baseline.fingerprint, seed_manifest.fingerprint);
    assert_ne!(baseline.digests.seeds, seed_manifest.digests.seeds);
    assert_eq!(
        baseline.digests.migrations,
        seed_manifest.digests.migrations
    );

    let extra_seed = TempDir::new("extra-seed");
    let mut inputs = base_inputs(&extra_seed);
    inputs.seed_dirs.push(extra_seed.path().join("more-seeds"));
    extra_seed.write("more-seeds/extra.sql", "INSERT INTO t (id) VALUES (3);\n");
    let extra_seed_manifest = fingerprint(&inputs).expect("extra seed change");
    assert_ne!(baseline.digests.seeds, extra_seed_manifest.digests.seeds);
    assert_ne!(baseline.fingerprint, extra_seed_manifest.fingerprint);

    let format_dep = TempDir::new("format-dep");
    let mut inputs = base_inputs(&format_dep);
    inputs
        .format_dependencies
        .insert("trixdb.manifest".to_string(), "2".to_string());
    let dep_manifest = fingerprint(&inputs).expect("format dep change");
    assert_ne!(baseline.fingerprint, dep_manifest.fingerprint);
    assert_ne!(
        baseline.digests.format_dependencies,
        dep_manifest.digests.format_dependencies
    );
    assert_eq!(baseline.digests.seeds, dep_manifest.digests.seeds);

    // Config map iteration order never leaks into the canonical manifest.
    let order_a = TempDir::new("order-a");
    let mut inputs_a = base_inputs(&order_a);
    let mut map = BTreeMap::new();
    map.insert("b".to_string(), "2".to_string());
    map.insert("a".to_string(), "1".to_string());
    inputs_a.config = map;
    let order_b = TempDir::new("order-b");
    let mut inputs_b = base_inputs(&order_b);
    let mut map = BTreeMap::new();
    map.insert("a".to_string(), "1".to_string());
    map.insert("b".to_string(), "2".to_string());
    inputs_b.config = map;
    assert_eq!(
        fingerprint_bytes(&inputs_a).expect("a"),
        fingerprint_bytes(&inputs_b).expect("b")
    );
}

#[test]
fn stale_manifest_rejected_and_package_tamper_detected() {
    let temp = TempDir::new("tamper");
    let inputs = base_inputs(&temp);
    let output = temp.path().join("out");
    let resource_root = output.join("trixdb/migrations");
    let manifest = package(&inputs, &output, "trixdb/migrations").expect("package");
    assert_eq!(
        verify_package_dir(&resource_root).expect("valid package"),
        manifest
    );
    assert_eq!(
        verify_manifest(&resource_root.join("manifest.json"), &inputs).expect("current manifest"),
        manifest
    );

    // Modify staged migration content (same size) -> hash tamper.
    let staged_migration = resource_root.join("migrations/V001__init.sql");
    fs::write(&staged_migration, b"CREATE TABLE x (id INT PRIMARY KEY);\n").expect("tamper");
    let error = verify_package_dir(&resource_root).expect_err("tampered resource");
    match error {
        Error::TamperedResource {
            path,
            expected_size,
            actual_size,
            ..
        } => {
            assert_eq!(path, "migrations/V001__init.sql");
            assert_eq!(expected_size, actual_size);
        }
        other => panic!("expected TamperedResource, got {other:?}"),
    }
    // Restore original content from the input file.
    fs::copy(
        temp.path().join("migrations/V001__init.sql"),
        &staged_migration,
    )
    .expect("restore staged migration");
    verify_package_dir(&resource_root).expect("restored package verifies");

    // Delete a staged seed -> missing resource.
    fs::remove_file(resource_root.join("seeds/seed.sql")).expect("remove seed");
    let error = verify_package_dir(&resource_root).expect_err("missing seed");
    assert!(
        matches!(&error, Error::MissingResource(path) if path == "seeds/seed.sql"),
        "{error:?}"
    );
    fs::copy(
        temp.path().join("seeds/seed.sql"),
        resource_root.join("seeds/seed.sql"),
    )
    .expect("restore staged seed");
    verify_package_dir(&resource_root).expect("restored package verifies");

    // Unexpected extra file in the staged tree -> rejection.
    temp.write(
        "out/trixdb/migrations/migrations/V999__extra.sql",
        "select 1;\n",
    );
    let error = verify_package_dir(&resource_root).expect_err("unexpected resource");
    assert!(
        matches!(&error, Error::UnexpectedResource(path) if path == "migrations/V999__extra.sql"),
        "{error:?}"
    );
    fs::remove_file(resource_root.join("migrations/V999__extra.sql")).expect("remove extra");

    // Missing manifest file.
    let empty_dir = temp.path().join("empty-resource-dir");
    fs::create_dir_all(&empty_dir).expect("empty dir");
    assert!(verify_package_dir(&empty_dir).is_err());

    // Tampered manifest metadata (dialect changed without digest update).
    let manifest_path = resource_root.join("manifest.json");
    let original_bytes = fs::read(&manifest_path).expect("read manifest");
    let mutated =
        words(&original_bytes).replace("\"dialect\": \"mysql\"", "\"dialect\": \"oracle\"");
    fs::write(&manifest_path, mutated.as_bytes()).expect("write tampered manifest");
    let error = verify_package_dir(&resource_root).expect_err("tampered manifest");
    assert!(matches!(error, Error::InvalidManifest(_)), "{error:?}");

    // Non-canonical formatting is rejected.
    let mut pretty = original_bytes.clone();
    pretty.extend_from_slice(b"\n");
    fs::write(&manifest_path, &pretty).expect("write noncanonical manifest");
    let error = parse_manifest_bytes(&pretty).expect_err("noncanonical manifest");
    assert!(matches!(error, Error::InvalidManifest(_)), "{error:?}");
    fs::write(&manifest_path, &original_bytes).expect("restore manifest");

    // Input changed after packaging -> stale manifest rejection with clear details.
    temp.write(
        "migrations/V001__init.sql",
        "CREATE TABLE t (id BIGINT PRIMARY KEY);\n",
    );
    let error = verify_manifest(&manifest_path, &inputs).expect_err("stale manifest");
    match error {
        Error::StaleManifest { details, .. } => {
            assert!(
                details.iter().any(|detail| detail.contains("migration")),
                "{details:?}"
            );
        }
        other => panic!("expected StaleManifest, got {other:?}"),
    }
    let other_temp = TempDir::new("stale-other");
    let mut other_inputs = base_inputs(&other_temp);
    other_inputs.dialect = Dialect::Oracle;
    temp.write(
        "migrations/V001__init.sql",
        "CREATE TABLE t (id INT PRIMARY KEY);\n",
    );
    let error = verify_manifest(&manifest_path, &other_inputs).expect_err("wrong inputs");
    assert!(matches!(error, Error::StaleManifest { .. }), "{error:?}");
}

#[test]
fn package_clean_generation_replaces_stale_root() {
    let temp = TempDir::new("clean");
    let inputs = base_inputs(&temp);
    let output = temp.path().join("out");
    fs::create_dir_all(&output).expect("create output");
    fs::write(output.join("keep-me.txt"), "outside resource root").expect("write sibling");

    package(&inputs, &output, "trixdb/migrations").expect("first package");
    assert!(
        output
            .join("trixdb/migrations/migrations/V002__index.sql")
            .exists()
    );

    fs::remove_file(temp.path().join("migrations/V002__index.sql")).expect("remove v2");
    temp.write("migrations/V003__new.sql", "select 3;\n");
    let manifest = package(&inputs, &output, "trixdb/migrations").expect("second package");
    assert_eq!(manifest.migrations.len(), 2);
    let resource_root = output.join("trixdb/migrations");
    assert!(!resource_root.join("migrations/V002__index.sql").exists());
    assert!(resource_root.join("migrations/V003__new.sql").exists());
    assert!(
        output.join("keep-me.txt").exists(),
        "sibling file untouched"
    );
    verify_package_dir(&resource_root).expect("clean package verifies");

    // Custom nested root is honored.
    package(&inputs, &output, "custom/resources").expect("custom root");
    verify_package_dir(&output.join("custom/resources")).expect("custom root verifies");
    assert!(output.join("custom/resources/manifest.json").exists());
}

#[test]
fn cli_fingerprint_package_verify_and_stale_failure() {
    let temp = TempDir::new("cli");
    temp.write("migrations/V001__init.sql", "select 1;\n");
    temp.write("seeds/seed.sql", "select 'seed';\n");
    temp.write(
        "config.properties",
        "# comment\nschema=from-file\napp.name=from-file\n",
    );
    let binary = env!("CARGO_BIN_EXE_trixdb-migrations");
    let migrations = temp.path().join("migrations");
    let seeds = temp.path().join("seeds");
    let config_file = temp.path().join("config.properties");
    let output_manifest = temp.path().join("fingerprinted.json");

    let run = |args: &[&str]| {
        Command::new(binary)
            .current_dir(temp.path())
            .args(args)
            .output()
            .expect("run trixdb-migrations")
    };

    let inputs_lib = MigrationInputs::new(&migrations, Dialect::Mysql)
        .with_seed_dir(&seeds)
        .with_config("app.name", "from-cli")
        .with_config("schema", "from-file")
        .with_format_dependency("trixdb.manifest", "1");
    let expected = fingerprint_bytes(&inputs_lib).expect("library manifest");

    let output = run(&[
        "fingerprint",
        "--migrations-dir",
        migrations.to_str().unwrap(),
        "--dialect",
        "mysql",
        "--seed-dir",
        seeds.to_str().unwrap(),
        "--config-file",
        config_file.to_str().unwrap(),
        "--config",
        "app.name=from-cli",
        "--format-dep",
        "trixdb.manifest=1",
    ]);
    assert!(output.status.success(), "stderr: {}", words(&output.stderr));
    assert_eq!(output.stdout, expected, "CLI stdout equals library bytes");
    let stdout_manifest = parse_manifest_bytes(&output.stdout).expect("stdout manifest");
    let cli_config: BTreeMap<&str, &str> = stdout_manifest
        .config
        .iter()
        .map(|entry| (entry.key.as_str(), entry.value.as_str()))
        .collect();
    assert_eq!(cli_config.get("schema"), Some(&"from-file"));
    assert_eq!(cli_config.get("app.name"), Some(&"from-cli"));

    let output = run(&[
        "fingerprint",
        "--migrations-dir",
        migrations.to_str().unwrap(),
        "--dialect",
        "mysql",
        "--seed-dir",
        seeds.to_str().unwrap(),
        "--config-file",
        config_file.to_str().unwrap(),
        "--config",
        "app.name=from-cli",
        "--format-dep",
        "trixdb.manifest=1",
        "--output",
        output_manifest.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "stderr: {}", words(&output.stderr));
    assert_eq!(fs::read(&output_manifest).unwrap(), expected);

    let package_output = temp.path().join("packaged");
    let output = run(&[
        "package",
        "--migrations-dir",
        migrations.to_str().unwrap(),
        "--dialect",
        "mysql",
        "--seed-dir",
        seeds.to_str().unwrap(),
        "--config-file",
        config_file.to_str().unwrap(),
        "--config",
        "app.name=from-cli",
        "--format-dep",
        "trixdb.manifest=1",
        "--output-dir",
        package_output.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "stderr: {}", words(&output.stderr));
    let resource_root = package_output.join("trixdb/migrations");
    assert_eq!(
        fs::read(resource_root.join("manifest.json")).unwrap(),
        expected
    );

    let output = run(&["verify", "--package-dir", resource_root.to_str().unwrap()]);
    assert!(output.status.success(), "stderr: {}", words(&output.stderr));
    assert!(words(&output.stdout).contains("package is valid"));

    let output = run(&[
        "verify",
        "--manifest",
        resource_root.join("manifest.json").to_str().unwrap(),
        "--migrations-dir",
        migrations.to_str().unwrap(),
        "--dialect",
        "mysql",
        "--seed-dir",
        seeds.to_str().unwrap(),
        "--config-file",
        config_file.to_str().unwrap(),
        "--config",
        "app.name=from-cli",
        "--format-dep",
        "trixdb.manifest=1",
    ]);
    assert!(output.status.success(), "stderr: {}", words(&output.stderr));
    assert!(words(&output.stdout).contains("manifest is current"));

    // Stale manifest: change migration input, keep the old manifest.
    temp.write("migrations/V001__init.sql", "select 2;\n");
    let output = run(&[
        "verify",
        "--manifest",
        resource_root.join("manifest.json").to_str().unwrap(),
        "--migrations-dir",
        migrations.to_str().unwrap(),
        "--dialect",
        "mysql",
        "--seed-dir",
        seeds.to_str().unwrap(),
        "--config-file",
        config_file.to_str().unwrap(),
        "--config",
        "app.name=from-cli",
        "--format-dep",
        "trixdb.manifest=1",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = words(&output.stderr);
    assert!(stderr.contains("stale or mismatched manifest"), "{stderr}");
    assert!(
        stderr.contains("migration files or order changed"),
        "{stderr}"
    );

    // Staged corruption is rejected by the verify CLI.
    fs::write(resource_root.join("seeds/seed.sql"), "select 'evil';").expect("tamper seed");
    let output = run(&["verify", "--package-dir", resource_root.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = words(&output.stderr);
    assert!(stderr.contains("tampered packaged resource"), "{stderr}");

    // Wrong dialect is a clear error and non-zero exit.
    let output = run(&[
        "fingerprint",
        "--migrations-dir",
        migrations.to_str().unwrap(),
        "--dialect",
        "sqlite",
    ]);
    assert_ne!(output.status.code(), Some(0));
    assert!(words(&output.stderr).contains("unsupported dialect"));
}

#[test]
fn build_script_helpers_emit_rerun_directives_and_stage() {
    let temp = TempDir::new("build-script");
    let inputs = base_inputs(&temp).with_watch_path(temp.write("config.properties", "a=b\n"));
    let directives = rerun_directives(&inputs).expect("directives");
    let joined = directives.join("\n");
    assert!(joined.contains("cargo:rerun-if-changed="));
    assert!(joined.contains("migrations"));
    assert!(joined.contains("V001__init.sql"));
    assert!(joined.contains("V002__index.sql"));
    assert!(joined.contains("seed.sql"));
    assert!(joined.contains("config.properties"));

    let out_dir = temp.path().join("target-out");
    let manifest = package_for_build_script(&inputs, &out_dir, "trixdb/migrations")
        .expect("build script package");
    assert_eq!(
        fs::read(out_dir.join("trixdb/migrations/manifest.json")).unwrap(),
        manifest.to_canonical_bytes().unwrap()
    );
    assert!(
        out_dir
            .join("trixdb/migrations/migrations/V001__init.sql")
            .exists()
    );
    verify_package_dir(&out_dir.join("trixdb/migrations")).expect("build script output verifies");
}

#[test]
fn committed_java_fixture_manifest_matches_rust_fixture() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fixture_manifest = crate_dir
        .join("../../java/trixdb-migrations/src/test/resources/io/trixdb/migrations/fixture/manifest.json");
    let expected = fs::read(&fixture_manifest).expect("read committed fixture manifest");
    let actual = fingerprint_bytes(&fixture_inputs()).expect("fingerprint fixture inputs");
    assert_eq!(
        words(&actual),
        words(&expected),
        "cross-language fixture manifest must match Rust canonical output"
    );
    parse_manifest_bytes(&expected).expect("committed fixture manifest validates");
}

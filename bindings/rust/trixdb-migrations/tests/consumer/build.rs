use std::env;
use std::path::PathBuf;

use trixdb_migrations::build_script::package_for_build_script;
use trixdb_migrations::{Dialect, MigrationInputs};

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));

    let mut inputs = MigrationInputs::new(manifest_dir.join("migrations"), Dialect::Oracle)
        .with_config("schema", "orders")
        .with_config("seed.mode", "fixture")
        .with_format_dependency("trixdb.manifest", "1")
        .with_seed_dir(manifest_dir.join("seeds"))
        .with_seed_file(manifest_dir.join("extra_seed.sql"))
        .with_watch_path(manifest_dir.join("config").join("migrations.properties"));

    // Demonstrates that a consuming build script resolves its own config while
    // the packaging tool stays independent of the application.
    inputs
        .config
        .insert("app.name".to_string(), "orders-consumer".to_string());

    package_for_build_script(&inputs, &out_dir, "trixdb/migrations")
        .expect("package migration resources in build.rs");
}

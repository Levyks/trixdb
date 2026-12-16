//! Facade-level database fixtures for the network tests (G04).
#![allow(dead_code)]

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
#[path = "accounts.rs"]
pub mod accounts;

use trixdb::Database;

fn provision(db: &Database, provision: impl FnOnce(&mut dyn FnMut(&str))) {
    let mut owner = db.session().unwrap();
    provision(&mut |sql| {
        owner
            .execute(sql, &[])
            .unwrap_or_else(|error| panic!("fixture statement `{sql}` failed: {error}"));
    });
}

/// A fresh in-memory database holding the [`accounts::DEVELOPER`] account.
pub fn developer_database() -> Database {
    let db = Database::in_memory().unwrap();
    provision(&db, accounts::provision_developer);
    db
}

/// Provision [`accounts::DEVELOPER`] into an existing database (for example a
/// template seed before it is frozen).
pub fn add_developer(db: &Database) {
    provision(db, accounts::provision_developer);
}

/// A fresh in-memory database holding the listener-matrix principals.
pub fn matrix_database() -> Database {
    let db = Database::in_memory().unwrap();
    provision(&db, accounts::matrix::provision);
    db
}




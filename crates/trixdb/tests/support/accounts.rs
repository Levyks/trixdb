//! Shared account fixture for the network tests (G04).
//!
//! Listeners authenticate against the catalog by default, so a test that
//! connects over a socket provisions real accounts first, through a trusted
//! embedded owner session. The helpers take a statement runner instead of a
//! concrete session type so the facade tests and the server-crate tests
//! (which include this file with `#[path]`) share one copy:
//!
//! ```ignore
//! let mut owner = db.session()?;
//! accounts::provision_developer(&mut |sql| { owner.execute(sql, &[]).unwrap(); });
//! ```
//!
//! The passwords are fixture values for in-memory test databases only.
#![allow(dead_code)]

/// Statement runner over an embedded owner session.
#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
pub type Exec<'a> = &'a mut dyn FnMut(&str);

/// A developer account for tests that exercise SQL over a socket and are not
/// about authentication: a catalog user holding `DBA`.
pub const DEVELOPER: &str = "scott";
pub const DEVELOPER_PASSWORD: &str = "fixture-scott-pw";

/// Create [`DEVELOPER`] with [`DEVELOPER_PASSWORD`] and `DBA`.
pub fn provision_developer(exec: Exec<'_>) {
    exec(&format!(
        "CREATE USER {DEVELOPER} IDENTIFIED BY \"{DEVELOPER_PASSWORD}\""
    ));
    exec(&format!("GRANT DBA TO {DEVELOPER}"));
}

/// The principal classes of the listener matrix. Each constant is a catalog
/// name (folded to upper case) except `GHOST`, which is deliberately absent.
pub mod matrix {
    pub const ORDINARY: &str = "ord_user";
    pub const ORDINARY_PASSWORD: &str = "ord-pw";
    pub const VIEW_ONLY: &str = "view_user";
    pub const VIEW_ONLY_PASSWORD: &str = "view-pw";
    pub const NO_SESSION: &str = "nosession_user";
    pub const NO_SESSION_PASSWORD: &str = "nosession-pw";
    /// A user created without `IDENTIFIED BY`: no stored verifier.
    pub const NO_VERIFIER: &str = "noverifier_user";
    /// A role: not a user, whatever password is offered.
    pub const ROLE: &str = "staff_role";
    /// Never created.
    pub const GHOST: &str = "ghost_user";
    /// The shared development password used by the development-mode rows.
    pub const DEV_PASSWORD: &str = "dev-matrix-pw";
    /// Owner of the data the view-only user may read through a view.
    pub const APP: &str = "app";

    /// Provision the matrix principals. `APP.ITEMS` holds one row
    /// (`1, 'visible'`) and `APP.ITEMS_V` exposes it; `VIEW_ONLY` may only
    /// log in and `SELECT` the view; `ORDINARY` holds `CONNECT, RESOURCE`.
    pub fn provision(exec: super::Exec<'_>) {
        exec(&format!("CREATE USER {APP} IDENTIFIED BY \"app-pw\""));
        exec(&format!("GRANT DBA TO {APP}"));
        exec(&format!(
            "CREATE TABLE {APP}.items (id NUMBER PRIMARY KEY, val VARCHAR2(20))"
        ));
        exec(&format!("INSERT INTO {APP}.items VALUES (1, 'visible')"));
        exec("COMMIT");
        exec(&format!(
            "CREATE VIEW {APP}.items_v AS SELECT id, val FROM {APP}.items"
        ));
        exec(&format!(
            "CREATE USER {ORDINARY} IDENTIFIED BY \"{ORDINARY_PASSWORD}\""
        ));
        exec(&format!("GRANT CONNECT, RESOURCE TO {ORDINARY}"));
        exec(&format!(
            "CREATE USER {VIEW_ONLY} IDENTIFIED BY \"{VIEW_ONLY_PASSWORD}\""
        ));
        exec(&format!("GRANT CREATE SESSION TO {VIEW_ONLY}"));
        exec(&format!("GRANT SELECT ON {APP}.items_v TO {VIEW_ONLY}"));
        exec(&format!(
            "CREATE USER {NO_SESSION} IDENTIFIED BY \"{NO_SESSION_PASSWORD}\""
        ));
        exec(&format!("CREATE USER {NO_VERIFIER}"));
        exec(&format!("CREATE ROLE {ROLE}"));
    }
}




//! Embedded facade API for TrixDB.
//!
//! The facade is intentionally thin: all durable state and execution logic live
//! in [`trixdb_sql::Engine`], while this crate provides the ergonomic embedding
//! surface and re-exports the public types applications need.
//!
//! The embedded surface end to end — text execution with typed outcomes,
//! explicit prepare with changing bind sets, lazy cursors, bounded
//! collection, rollback, early close and a template child outliving its
//! parent:
//!
//! ```rust
//! use trixdb::{Database, DbError, Outcome, Value};
//!
//! # fn main() -> Result<(), DbError> {
//! let db = Database::in_memory()?;
//! let mut s = db.session();
//! s.execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])?;
//!
//! // One prepared handle, changing bind sets, mutation counts per execution.
//! let insert = s.prepare("INSERT INTO items VALUES (:1, :2)")?;
//! for (id, v) in [(1i64, 10i64), (2, 20), (3, 30)] {
//!     let execution = s
//!         .execute_prepared(&insert, &[Value::Int64(id), Value::Int64(v)])?;
//!     let Outcome::Mutation(mutation) = execution.outcome else {
//!         panic!("inserts are mutations")
//!     };
//!     assert_eq!(mutation.affected, 1);
//! }
//!
//! // DML pends until commit: rolling back here undoes all three inserts
//! // (the CREATE TABLE implicit-committed itself, Oracle-style).
//! s.rollback()?;
//! let empty = s.query("SELECT id FROM items", &[])?;
//! assert_eq!(empty.into_rows()?.len(), 0, "rollback undid the inserts");
//!
//! // Reinsert and commit; lazy cursor streams rows on demand.
//! for (id, v) in [(1i64, 10i64), (2, 20)] {
//!     s.execute_prepared(&insert, &[Value::Int64(id), Value::Int64(v)])?;
//! }
//! s.commit()?;
//! let mut cursor = s.query("SELECT id FROM items ORDER BY id", &[])?;
//! assert_eq!(cursor.fetch(1, 4096)?.len(), 1);
//! cursor.close()?; // early close: remaining rows are never produced
//!
//! // A frozen template forks independent children that outlive the parent.
//! let template = db.memory_template()?;
//! drop(db);
//! let child = template.fork()?;
//! let mut check = child.session();
//! let rows = check.query("SELECT COUNT(*) FROM items", &[])?;
//! assert_eq!(rows.into_rows()?[0].values[0], Value::Int64(2));
//! # Ok(())
//! # }
//! ```

#[cfg(feature = "redb")]
use std::path::Path;

#[cfg(feature = "mysql")]
pub use trixdb_server_mysql::{MysqlHandle, MysqlOptions};
pub use trixdb_core::{
    ColumnMeta, DataType, DbError, Diagnostic, Fault, FaultContext, Phase, Retry, Row, Value,
    Vendor,
};

/// Client-facing renderings of an error. [`DbError`] is the semantic
/// condition: match it for a stable kind, ask [`DbError::retry`] and
/// [`DbError::outcome_unknown`] whether and how to retry. These modules turn
/// a condition into the number, SQLSTATE and text an Oracle or a MySQL client
/// would see.
pub mod diagnostics {
    pub use trixdb_sql::dialect::{mysql, oracle};
}
#[cfg(any(feature = "tns", feature = "tns-smol"))]
pub use trixdb_server_tns::{AsyncRuntime, TnsError, TnsHandle, TnsOptions};
#[cfg(feature = "tns-smol")]
pub use trixdb_server_tns::{SmolRuntime, SmolTcpListener};
#[cfg(feature = "tns")]
pub use trixdb_server_tns::{TokioRuntime, TokioTcpListener};
pub use trixdb_core::Dialect;
pub use trixdb_sql::{
    EngineOptions, Execution, MutationResult, Outcome, QueryCursor, Session,
    SessionConfig, StatementKind,
};
pub use trixdb_sql::prepared;
#[cfg(any(feature = "tns", feature = "tns-smol", feature = "mysql"))]
pub use trixdb_sql::auth::ListenerAuth;
pub use trixdb_storage::RedbDurability;

use trixdb_sql::Engine;

/// A database instance embedded in the current process.
///
/// Cloning is cheap: every clone shares the same underlying engine, storage,
/// transaction coordinator, and catalog. Network listeners created through the
/// server crate share that same engine rather than opening another database.
#[derive(Clone)]
pub struct Database {
    engine: Engine,
}

/// Frozen committed image of an in-memory database, used as a test fixture
/// template.
///
/// The template is opaque, cheaply cloneable and `Send + Sync`. It shares no
/// runtime, engine, worker thread, session, lock, statement cache or open
/// transaction with databases forked from it. [`MemoryTemplate::fork`] opens
/// an independent in-memory child whose initial committed state is exactly
/// the captured instant; children cannot observe later parent or sibling
/// writes, and their own writes never propagate anywhere else.
///
/// The capture covers only committed physical data at one instant. A commit
/// concurrent with capture appears wholly before or wholly after the cut;
/// uncommitted transaction state is never part of the image. Persistent
/// file-backed databases are rejected with [`DbError::Unsupported`].
#[derive(Clone)]
pub struct MemoryTemplate {
    image: trixdb_storage::MemoryImage,
    /// Immutable committed catalog cut captured atomically with the storage
    /// image (M2.3). Children initialize their own publication cell from
    /// this shared immutable state instead of re-decoding every catalog
    /// entry from storage — fork cost stays flat in table count.
    catalog_state: std::sync::Arc<trixdb_sql::catalog::CatalogState>,
}

impl MemoryTemplate {
    /// Open an independent in-memory child database with deterministic
    /// maintenance defaults (background retention janitor disabled).
    pub fn fork(&self) -> Result<Database, DbError> {
        self.fork_with_options(EngineOptions {
            retention_janitor_interval: None,
            ..Default::default()
        })
    }

    /// Open an independent in-memory child database with explicit engine
    /// maintenance options.
    pub fn fork_with_options(&self, options: EngineOptions) -> Result<Database, DbError> {
        Ok(Database {
            engine: trixdb_sql::Engine::from_template_child(
                self.image.open_storage()?,
                options,
                self.catalog_state.clone(),
            )?,
        })
    }
}

/// Fallible builder for configuring [`Database`] options (G18).
#[derive(Debug, Clone, Default)]
pub struct DatabaseBuilder {
    options: EngineOptions,
}

impl DatabaseBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(feature = "redb")]
    pub fn durability(mut self, durability: trixdb_storage::RedbDurability) -> Self {
        self.options.redb_durability = durability;
        self
    }

    pub fn unique_build_budget(mut self, bytes: usize) -> Self {
        self.options.unique_build_budget = bytes;
        self
    }

    pub fn in_memory(self) -> Result<Database, DbError> {
        Database::in_memory_with_options(self.options)
    }

    #[cfg(feature = "redb")]
    pub fn open(self, path: impl AsRef<Path>) -> Result<Database, DbError> {
        Database::open_with_options(path, self.options)
    }
}

/// Exclusive transaction guard (G18): no `DerefMut` escape to raw `Session`.
/// Rolls back an active owned scope on drop; never rolls back an already
/// settled commit.
pub struct TransactionGuard<'s> {
    session: &'s mut Session,
    settled: bool,
}

impl<'s> TransactionGuard<'s> {
    pub fn begin(session: &'s mut Session) -> Result<Self, DbError> {
        let sql = match session.config().dialect {
            trixdb_core::Dialect::Oracle => "SET TRANSACTION READ WRITE",
            trixdb_core::Dialect::MySql => "START TRANSACTION",
        };
        session.execute(sql, &[])?;
        Ok(Self {
            session,
            settled: false,
        })
    }

    pub fn execute(&mut self, sql: &str, params: &[Value]) -> Result<Outcome, DbError> {
        Ok(self.session.execute(sql, params)?.outcome)
    }

    pub fn query(&mut self, sql: &str, params: &[Value]) -> Result<trixdb_sql::QueryCursor, DbError> {
        self.session.query(sql, params)
    }

    pub fn commit(mut self) -> Result<(), DbError> {
        self.session.commit()?;
        self.settled = true;
        Ok(())
    }

    pub fn rollback(mut self) -> Result<(), DbError> {
        self.session.rollback()?;
        self.settled = true;
        Ok(())
    }
}

impl Drop for TransactionGuard<'_> {
    fn drop(&mut self) {
        if !self.settled {
            let _ = self.session.rollback();
        }
    }
}

/// Cardinality-checked query helpers pulling at most 2 rows (G19).
pub fn query_one(
    session: &mut Session,
    sql: &str,
    params: &[Value],
) -> Result<(Vec<ColumnMeta>, Row), DbError> {
    let mut cursor = session.query(sql, params)?;
    let schema = cursor.schema().to_vec();
    let Some(first) = cursor.next_row()? else {
        return Err(DbError::TypeMismatch("query_one returned 0 rows".into()));
    };
    if cursor.next_row()?.is_some() {
        return Err(DbError::TypeMismatch(
            "query_one returned more than 1 row".into(),
        ));
    }
    Ok((schema, first))
}

pub fn query_optional(
    session: &mut Session,
    sql: &str,
    params: &[Value],
) -> Result<(Vec<ColumnMeta>, Option<Row>), DbError> {
    let mut cursor = session.query(sql, params)?;
    let schema = cursor.schema().to_vec();
    let Some(first) = cursor.next_row()? else {
        return Ok((schema, None));
    };
    if cursor.next_row()?.is_some() {
        return Err(DbError::TypeMismatch(
            "query_optional returned more than 1 row".into(),
        ));
    }
    Ok((schema, Some(first)))
}

impl Database {
    /// Fallible builder for configuring durability and engine options (G18).
    pub fn builder() -> DatabaseBuilder {
        DatabaseBuilder::new()
    }

    /// Open or create a persistent database rooted at `path`.
    #[cfg(feature = "redb")]
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DbError> {
        Ok(Self {
            engine: Engine::open(path)?,
        })
    }

    /// Create an ephemeral in-memory database intended for tests and embedded
    /// short-lived workloads. Startup spawns the database's own commit
    /// coordinator thread, and the engine may spawn a retention janitor when
    /// constructed inside a Tokio runtime; use `in_memory_with_options` or a
    /// [`MemoryTemplate`] fork to control that background work.
    pub fn in_memory() -> Result<Self, DbError> {
        Ok(Self {
            engine: Engine::in_memory()?,
        })
    }

    /// Open or create a persistent database with explicit engine maintenance options.
    #[cfg(feature = "redb")]
    pub fn open_with_options(
        path: impl AsRef<Path>,
        options: EngineOptions,
    ) -> Result<Self, DbError> {
        Ok(Self {
            engine: Engine::open_with_options(path, options)?,
        })
    }

    /// Create an ephemeral in-memory database with explicit engine maintenance options.
    pub fn in_memory_with_options(options: EngineOptions) -> Result<Self, DbError> {
        Ok(Self {
            engine: Engine::in_memory_with_options(options)?,
        })
    }

    /// Capture this database's committed state as a frozen in-memory
    /// template. Only committed physical data is captured: a concurrent
    /// commit appears wholly before or wholly after the cut, so callers that
    /// need their own seeding writes must wait for the seeding commit to
    /// return first. Persistent backends are rejected.
    pub fn memory_template(&self) -> Result<MemoryTemplate, DbError> {
        let (image, catalog_state) = self.engine.memory_template_cut()?;
        Ok(MemoryTemplate {
            image,
            catalog_state,
        })
    }

    /// Convenience shorthand for `database.memory_template()?.fork()`: an
    /// independent in-memory child forked from the current committed state.
    pub fn fork_in_memory(&self) -> Result<Self, DbError> {
        self.memory_template()?.fork()
    }

    /// Start a session with the default Oracle profile. One session owns one
    /// mutable transaction context; there is no hidden global session.
    pub fn session(&self) -> Session {
        self.engine.session(SessionConfig::oracle())
    }

    /// Start a session with explicit configuration, e.g.
    /// `SessionConfig::mysql()` or a custom schema/autocommit override.
    pub fn session_with(&self, config: SessionConfig) -> Session {
        self.engine.session(config)
    }

    /// Start a session for the user named by `config.schema`. A user created
    /// with `CREATE USER` is subject to its grants; see [`Engine::login`].
    pub fn login(&self, config: SessionConfig) -> Result<Session, DbError> {
        self.engine.login(config)
    }

    /// Create a bootstrap `DBA` user with `password` if `user` does not yet
    /// exist in the catalog, atomically (see [`Engine::ensure_bootstrap_admin`]).
    /// Existing users (including rotated passwords) are never overwritten or
    /// elevated.
    pub fn ensure_bootstrap_admin(&self, user: &str, password: &str) -> Result<(), DbError> {
        self.engine.ensure_bootstrap_admin(user, password)
    }

    /// Start an Oracle-compatible TNS/TTI listener sharing this exact embedded
    /// engine instance, with the default [`TnsOptions`]: catalog-only
    /// authentication. Only users created with `CREATE USER ... IDENTIFIED BY`
    /// that hold `CREATE SESSION` can log in (see
    /// [`Database::ensure_bootstrap_admin`]); there is no default password.
    /// Loopback-only development access is an explicit option
    /// ([`TnsOptions::development_loopback`]). The listener is plaintext
    /// (no TLS, no native encryption): bind loopback or tunnel it.
    #[cfg(feature = "tns")]
    pub async fn serve_tns(&self, listen_addr: &str) -> Result<TnsHandle, TnsError> {
        self.serve_tns_with_options(listen_addr, TnsOptions::default())
            .await
    }

    /// Start an Oracle-compatible TNS/TTI listener with explicit options. The
    /// address the socket is actually bound to is validated against
    /// `options.auth` before any connection is accepted.
    #[cfg(feature = "tns")]
    pub async fn serve_tns_with_options(
        &self,
        listen_addr: &str,
        options: TnsOptions,
    ) -> Result<TnsHandle, TnsError> {
        trixdb_server_tns::serve(self.engine.clone(), listen_addr, options).await
    }

    /// Start a TNS listener on a socket the caller bound, validated against
    /// `options.auth` by its actual local address before accepting.
    #[cfg(feature = "tns")]
    pub async fn serve_tns_with_listener(
        &self,
        listener: std::net::TcpListener,
        options: TnsOptions,
    ) -> Result<TnsHandle, TnsError> {
        trixdb_server_tns::serve_with_std_listener(self.engine.clone(), listener, options).await
    }

    /// Start a MySQL-protocol listener sharing this exact embedded engine with
    /// catalog-only authentication: users created with `CREATE USER` that hold
    /// `CREATE SESSION` authenticate against their stored verifiers, nobody
    /// else does. Needs the `mysql` feature and Tokio. Plaintext: SSL is not
    /// offered, so bind loopback or tunnel it.
    #[cfg(feature = "mysql")]
    pub async fn serve_mysql(&self, listen_addr: &str) -> std::io::Result<MysqlHandle> {
        self.serve_mysql_with_options(listen_addr, MysqlOptions::default())
            .await
    }

    /// Start a MySQL-protocol listener with explicit options; the bound
    /// address is validated against `options.auth` before accepting.
    #[cfg(feature = "mysql")]
    pub async fn serve_mysql_with_options(
        &self,
        listen_addr: &str,
        options: MysqlOptions,
    ) -> std::io::Result<MysqlHandle> {
        trixdb_server_mysql::serve(self.engine.clone(), listen_addr, options).await
    }

    /// Start a MySQL-protocol listener on a socket the caller bound, validated
    /// against `options.auth` by its actual local address before accepting.
    #[cfg(feature = "mysql")]
    pub async fn serve_mysql_with_listener(
        &self,
        listener: std::net::TcpListener,
        options: MysqlOptions,
    ) -> std::io::Result<MysqlHandle> {
        trixdb_server_mysql::serve_with_std_listener(self.engine.clone(), listener, options).await
    }

    /// Start an Oracle-compatible TNS/TTI listener using an explicit [`AsyncRuntime`]
    /// (for example `TokioRuntime` or `SmolRuntime`) and catalog-only authentication.
    #[cfg(any(feature = "tns", feature = "tns-smol"))]
    pub async fn serve_tns_with_runtime<R: AsyncRuntime>(
        &self,
        listen_addr: &str,
        runtime: R,
    ) -> Result<TnsHandle, TnsError> {
        self.serve_tns_with_options_and_runtime(listen_addr, TnsOptions::default(), runtime)
            .await
    }

    /// Start an Oracle-compatible TNS/TTI listener with explicit options and [`AsyncRuntime`].
    #[cfg(any(feature = "tns", feature = "tns-smol"))]
    pub async fn serve_tns_with_options_and_runtime<R: AsyncRuntime>(
        &self,
        listen_addr: &str,
        options: TnsOptions,
        runtime: R,
    ) -> Result<TnsHandle, TnsError> {
        trixdb_server_tns::serve_with_runtime(self.engine.clone(), listen_addr, options, runtime)
            .await
    }

    /// Start a TNS listener on a runtime listener the caller bound (for
    /// example `smol::net::TcpListener` wrapped by the runtime), validated
    /// against `options.auth` by its actual local address before accepting.
    #[cfg(any(feature = "tns", feature = "tns-smol"))]
    pub async fn serve_tns_with_listener_and_runtime<R: AsyncRuntime>(
        &self,
        listener: R::Listener,
        options: TnsOptions,
        runtime: R,
    ) -> Result<TnsHandle, TnsError> {
        trixdb_server_tns::serve_with_listener_and_runtime(
            self.engine.clone(),
            listener,
            options,
            runtime,
        )
        .await
    }

    /// Flush backend-level volatile committed state. With default immediate
    /// durability this is a no-op; with explicit volatile redb durability it
    /// makes preceding commits durable without changing transaction semantics.
    pub fn sync(&self) -> Result<(), DbError> {
        self.engine.sync()
    }

    /// Run one retention pass synchronously. This is deterministic and therefore
    /// suitable for tests; the engine also runs the background janitor when it
    /// is available.
    pub fn run_retention_now(&self) -> Result<(), DbError> {
        self.engine.run_retention_now().map(|_| ())
    }
}

//! Dialect-neutral system relation framework.
//!
//! System relations (Oracle's data dictionary, MySQL's information_schema)
//! are typed, catalog-backed relations that resolve through the ordinary
//! binder and execute through the ordinary operators — joins, subqueries
//! and aggregation over them are ordinary SQL. This module owns the shared
//! contract; each dialect provider (submodule) owns its naming rules,
//! relation set and row projections. Nothing here names an Oracle or MySQL
//! relation: resolution is fully delegated to the provider selected by the
//! session dialect.
//!
//! Framework obligations (architecture invariant 1):
//! - registration and resolution: [`SystemRelationProvider::resolve`]
//! - qualified and unqualified identifiers: provider-owned rules
//! - typed column descriptors: [`SystemRelation::columns`]
//! - projection pushdown: [`SystemRelation::scan`] accepts the needed
//!   column ordinals; implementations apply them at row construction
//! - predicate pushdown where safe: ownership/visibility filtering is
//!   applied inside scan (USER_ vs ALL_ in Oracle, schema visibility in
//!   MySQL); arbitrary expression pushdown is a documented future extension
//!   of this API, never textual filtering
//! - streaming row production: [`RowStream`] is a pull iterator; executors
//!   consume rows one at a time with ordinary cancellation cooperation
//! - transaction-consistent catalog snapshots: [`ScanContext::txn`] is the
//!   same frozen read position every other scan operator uses
//! - session context: [`ScanContext::session`] carries the full config so
//!   providers can implement identity, visibility and privilege rules
//! - cancellation and resource budgets: rows flow through the ordinary
//!   executor machinery, which enforces both

pub mod mysql;
pub mod oracle;

use std::sync::Arc;

use trixdb_core::{ColumnMeta, DbError, Row};
use trixdb_storage::Transaction;

use crate::catalog::CatalogState;
use trixdb_core::Dialect;
use crate::config::SessionConfig;

/// What the engine offers a system relation at scan time. `txn` is the
/// transaction-consistent read position — the same frozen snapshot storage
/// scans read through. `session` carries dialect, current schema and
/// identity/authorization state for visibility and privilege filtering.
pub struct ScanContext<'a> {
    pub catalog: &'a CatalogState,
    pub txn: &'a Transaction,
    pub session: &'a SessionConfig,
    pub catalog_pin: Option<Arc<CatalogState>>,
    pub cancel: trixdb_core::cancel::Cancel,
    pub explain_only: bool,
    /// The principal id the statement was authorized as, when it is a created
    /// user: dictionary visibility must be that principal's, not whatever
    /// user the session name denotes by now.
    pub principal: Option<u64>,
}

/// The access of the statement's user on `catalog`. A statement run for a
/// created user carries that principal's id, so a user dropped and created
/// again under the same name is refused instead of being read as "no access
/// record", which dictionary views treat as the unrestricted owner.
pub(crate) fn scan_access<'a>(
    catalog: &'a CatalogState,
    user: &'a str,
    principal: Option<u64>,
) -> Result<Option<crate::security::Access<'a>>, DbError> {
    match principal {
        None => Ok(crate::security::Access::of(catalog, user)),
        Some(id) => crate::security::Access::of_subject(
            catalog,
            crate::security::Subject { name: user, id: Some(id) },
        )
        .map(Some)
        .ok_or_else(|| DbError::Identity(trixdb_core::IdentityFault::PrincipalGone { user: user.to_string() })),
    }
}

pub(crate) fn session_user(session: &SessionConfig) -> &str {
    if session.user.is_empty() {
        &session.schema
    } else {
        &session.user
    }
}

/// Streaming row production. Rows arrive in schema order (or projected
/// order when a projection was pushed). Implementations over in-memory
/// catalog state may collect small relation contents internally; genuinely
/// large relations must iterate lazily — the contract is streaming either
/// way.
pub type RowStream = Box<dyn Iterator<Item = Result<Row, DbError>> + Send>;

/// One typed system relation.
pub trait SystemRelation: Send + Sync {
    /// Typed column descriptors in schema order.
    fn columns(&self) -> Vec<ColumnMeta>;

    /// Produce rows. `projection` lists the zero-based column ordinals the
    /// consumer actually reads; `None` means the full schema. Pushed
    /// projections are applied at row construction and the emitted rows are
    /// in projection order — implementations that cannot project must not
    /// silently drop columns; the correct fallback is to ignore the
    /// projection and emit full rows (the caller shapes downstream by the
    /// scan-time schema either way — see the planner wiring).
    fn scan(&self, ctx: &ScanContext<'_>, projection: Option<&[usize]>)
    -> Result<RowStream, DbError>;
}

/// A resolved relation plus the qualifier its columns carry in binding
/// scope (how the query referred to it).
pub struct ResolvedSystemRelation {
    pub relation: Arc<dyn SystemRelation>,
    pub qualifier: String,
}

/// A dialect's system relation namespace. The provider owns every naming
/// rule: which names exist, how qualification works, what unqualified
/// resolution means (Oracle's PUBLIC synonym fallback, MySQL's mandatory
/// information_schema qualification). The generic planner contains none of
/// this.
pub trait SystemRelationProvider: Send + Sync {
    /// Resolve already-dialect-normalized object name parts (as produced by
    /// the parser/identifier layer for this dialect) to a relation.
    fn resolve(&self, parts: &[String], session: &SessionConfig)
    -> Option<ResolvedSystemRelation>;
}

/// The provider for one dialect. Every dialect has one — a dialect without
/// system relations of its own still answers through its provider so the
/// negative case is a provider decision, not planner logic.
pub fn provider_for(dialect: Dialect) -> &'static dyn SystemRelationProvider {
    match dialect {
        Dialect::Oracle => &oracle::ORACLE_PROVIDER,
        Dialect::MySql => &mysql::MYSQL_PROVIDER,
    }
}

/// Framework entry point used by the planner: resolve `parts` through the
/// provider of `dialect`. No dialect-specific naming logic exists outside
/// the providers.
pub fn resolve(
    dialect: Dialect,
    parts: &[String],
    session: &SessionConfig,
) -> Option<ResolvedSystemRelation> {
    provider_for(dialect).resolve(parts, session)
}

/// Streaming executor over a system relation row stream. Rows are pulled
/// one at a time through the ordinary executor interface, so downstream
/// operators, cancellation checks and byte budgets apply exactly as for
/// storage scans.
pub struct SystemRelationExec {
    schema: Vec<ColumnMeta>,
    rows: RowStream,
    cancel: trixdb_core::cancel::Cancel,
    poll_counter: usize,
}

impl SystemRelationExec {
    pub fn new(schema: Vec<ColumnMeta>, rows: RowStream) -> Self {
        Self {
            schema,
            rows,
            cancel: trixdb_core::cancel::Cancel::never(),
            poll_counter: 0,
        }
    }

    pub fn with_cancel(mut self, cancel: trixdb_core::cancel::Cancel) -> Self {
        self.cancel = cancel;
        self
    }
}

impl crate::executor::Executor for SystemRelationExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut crate::executor::RowBuf) -> Result<bool, DbError> {
        if self.poll_counter.is_multiple_of(256) {
            self.cancel.check()?;
        }
        self.poll_counter += 1;
        match self.rows.next() {
            Some(Ok(row)) => {
                *out.values_mut() = row.values;
                Ok(true)
            }
            Some(Err(error)) => Err(error),
            None => Ok(false),
        }
    }
}

/// Apply a pushed projection to one full-schema row. Central so providers
/// implement row construction once; the projection itself is the genuine
/// saving (unneeded values are never cloned into the output row).
pub fn project_row(values: Vec<trixdb_core::Value>, projection: Option<&[usize]>) -> Vec<trixdb_core::Value> {
    match projection {
        None => values,
        Some(ordinals) => ordinals
            .iter()
            .map(|&i| values.get(i).cloned().unwrap_or(trixdb_core::Value::Null))
            .collect(),
    }
}

//! Public embedded engine, session, transaction, and result API.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex as StdMutex};

use sqlparser::ast::Statement;
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_storage::{Storage, Transaction};

use crate::catalog::{
    Catalog, delete_partition_bucket_guard, next_sequence_value_committed, scan_partitions,
};
use crate::config::{Dialect, EngineOptions, SessionConfig};
use crate::ddl::{
    create_index, create_sequence, create_table, create_view, drop_object, drop_table_partitions,
    truncate_table_partitions,
};
use crate::dml::{delete, insert, update};
use crate::executor::collect;
use crate::parser::{ParsedStatement, parse_statement, split_statements};
use crate::partition::{expired_partitions, retention_cutoff};
use crate::planner::{
    QueryColumnUsage, ReadContext, analyze_query_column_usage, plan_query,
    plan_query_with_column_usage,
};
use crate::rowstore::delete_constraint_guards;
use crate::simple_plan::{SimpleSelectPlan, compile_simple_select, execute_simple_select};

#[derive(Debug)]
pub enum ExecResult {
    Rows(QueryResult),
    Affected(u64),
}

#[derive(Debug)]
pub struct QueryResult {
    schema: Vec<ColumnMeta>,
    rows: VecDeque<Row>,
}

impl QueryResult {
    pub fn new(schema: Vec<ColumnMeta>, rows: Vec<Row>) -> Self {
        Self {
            schema,
            rows: rows.into(),
        }
    }

    pub fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    /// Alias for embedded clients that think in terms of result columns.
    pub fn columns(&self) -> &[ColumnMeta] {
        self.schema()
    }

    pub fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        Ok(self.rows.pop_front())
    }

    pub fn into_rows(self) -> Vec<Row> {
        self.rows.into()
    }
}

/// Cloneable embedded database engine. Clones share the same storage,
/// committed catalog cache, and commit coordinator.
struct EngineInner {
    storage: Storage,
    catalog: Arc<Catalog>,
    retention_lock: Arc<tokio::sync::Mutex<()>>,
    /// Schema admission gate. Destructive DDL takes it exclusive for the
    /// whole statement — pre-snapshot, backfill and commit — so no row write
    /// can commit between the backfill snapshot and publication. DML commits
    /// take it shared across generation recheck and commit publication, so a
    /// DDL cannot slip a destructive change between validation and apply.
    /// The coordinator never touches this gate.
    schema_admission: Arc<tokio::sync::RwLock<()>>,
    /// Monotonic destructive schema generation. In-memory by design:
    /// staleness is an intra-instance interleaving property, and no
    /// transaction can span a reopen. Bumped only while exclusive admission
    /// is held, never decremented or reused.
    schema_generation: Arc<std::sync::atomic::AtomicU64>,
    janitor: StdMutex<Option<tokio::task::JoinHandle<()>>>,
    unique_build_budget: usize,
}

impl Drop for EngineInner {
    fn drop(&mut self) {
        if let Some(handle) = self
            .janitor
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            handle.abort();
        }
        // Close redb partition handles deterministically when the final Engine
        // clone is dropped. This is especially important on Windows, where a
        // lingering file lock prevents immediate reopening of the database.
        let _ = self.storage.close();
    }
}

#[derive(Clone)]
pub struct Engine {
    inner: Arc<EngineInner>,
}

impl Engine {
    pub fn in_memory() -> Result<Self, DbError> {
        Self::new(Storage::in_memory()?)
    }

    pub fn in_memory_with_options(options: EngineOptions) -> Result<Self, DbError> {
        Self::new_with_options(Storage::in_memory()?, options)
    }

    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, DbError> {
        Self::new(Storage::redb(path)?)
    }

    pub fn open_with_options(
        path: impl AsRef<std::path::Path>,
        options: EngineOptions,
    ) -> Result<Self, DbError> {
        Self::new_with_options(
            Storage::redb_with_durability(path, options.redb_durability)?,
            options,
        )
    }

    pub fn new(storage: Storage) -> Result<Self, DbError> {
        Self::new_with_options(storage, EngineOptions::default())
    }

    pub fn new_with_options(storage: Storage, options: EngineOptions) -> Result<Self, DbError> {
        let catalog = Catalog::load(&storage)?;
        let inner = Arc::new(EngineInner {
            storage,
            catalog: Arc::new(catalog),
            retention_lock: Arc::new(tokio::sync::Mutex::new(())),
            schema_admission: Arc::new(tokio::sync::RwLock::new(())),
            schema_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            janitor: StdMutex::new(None),
            unique_build_budget: options.unique_build_budget,
        });
        if let Some(period) = options.retention_janitor_interval
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let storage = inner.storage.clone();
            let catalog = inner.catalog.clone();
            let retention_lock = inner.retention_lock.clone();
            let schema_admission = inner.schema_admission.clone();
            let schema_generation = inner.schema_generation.clone();
            let handle = runtime.spawn(async move {
                let mut ticks = tokio::time::interval(period);
                // `interval` fires immediately the first time. Consume that
                // startup tick so the first maintenance pass happens after one
                // configured period rather than racing database initialization.
                ticks.tick().await;
                loop {
                    ticks.tick().await;
                    if let Err(error) = run_retention_pass(
                        &storage,
                        catalog.as_ref(),
                        retention_lock.as_ref(),
                        schema_admission.as_ref(),
                        schema_generation.as_ref(),
                        crate::datetime::now_micros(),
                    )
                    .await
                    {
                        tracing::warn!(%error, "background retention pass failed");
                    }
                }
            });
            *inner
                .janitor
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(handle);
        }
        Ok(Self { inner })
    }

    pub fn session(&self, config: SessionConfig) -> Session {
        Session {
            engine: self.clone(),
            config,
            txn: None,
            pending_statement_frame: None,
            poisoned: false,
            sequence_currval: HashMap::new(),
            catalog_dirty: false,
            txn_generation: 0,
            statement_cache: HashMap::new(),
            query_usage_cache: HashMap::new(),
            simple_plan_cache: HashMap::new(),
            instrumentation: crate::controls::PlanInstrumentation::new(),
        }
    }

    /// Run interval-partition retention once. Returns the number of dropped
    /// partitions. Physical removal is deliberately performed only after the
    /// catalog-removal commit succeeds; redb unlinks files when the last old
    /// snapshot handle is dropped.
    pub async fn run_retention_now(&self) -> Result<u64, DbError> {
        self.run_retention_at(crate::datetime::now_micros()).await
    }

    /// Run one retention pass with an explicit clock reading, in microseconds
    /// UTC. Tests use this to control the cutoff deterministically; production
    /// entry points pass the current time.
    pub async fn run_retention_at(&self, now_utc_micros: i64) -> Result<u64, DbError> {
        run_retention_pass(
            &self.inner.storage,
            self.inner.catalog.as_ref(),
            self.inner.retention_lock.as_ref(),
            self.inner.schema_admission.as_ref(),
            self.inner.schema_generation.as_ref(),
            now_utc_micros,
        )
        .await
    }

    pub fn storage(&self) -> &Storage {
        &self.inner.storage
    }

    pub fn catalog(&self) -> &Catalog {
        &self.inner.catalog
    }

    /// Flush backend-level volatile committed state. With the default
    /// immediate durability mode this is a no-op; with redb volatile commits it
    /// performs a durable empty redb commit per open partition file.
    pub fn sync(&self) -> Result<(), DbError> {
        self.inner.storage.sync()
    }
}

async fn run_retention_pass(
    storage: &Storage,
    catalog: &Catalog,
    retention_lock: &tokio::sync::Mutex<()>,
    schema_admission: &tokio::sync::RwLock<()>,
    schema_generation: &std::sync::atomic::AtomicU64,
    now: i64,
) -> Result<u64, DbError> {
    let _guard = retention_lock.lock().await;
    // Retention is destructive schema change: it retires partitions out from
    // under open writers. It takes exclusive admission like any DDL, and its
    // commits bump the destructive generation so overlapping writers are
    // rejected rather than silently writing into dropped partitions.
    let _schema_write = schema_admission.write().await;
    let mut any_committed = false;
    let mut dropped = 0u64;
    for table in catalog.tables() {
        let Some(spec) = &table.partition else {
            continue;
        };
        let Some((unit, count)) = spec.retention else {
            continue;
        };
        let cutoff = retention_cutoff(now, unit, count)?;
        let mut txn = storage.begin()?;
        let parts = scan_partitions(&txn, table.id)?;
        let expired = expired_partitions(&parts, cutoff);
        if expired.is_empty() {
            txn.rollback();
            continue;
        }
        for partition in &expired {
            // Row and index entries are removed wholesale with the physical
            // partition, but uniqueness guards deliberately live in metadata
            // partition zero. Remove exactly the guards belonging to rows in
            // the expired partition before publishing its metadata removal.
            let (row_start, row_end) = trixdb_storage::key_codec::table_range(table.id);
            for (_, encoded) in txn.scan(partition.id, &row_start, &row_end)? {
                let row = trixdb_storage::key_codec::decode_row(&encoded)?;
                delete_constraint_guards(&mut txn, &table, &row)?;
            }
            crate::catalog::delete_partition_metadata(&mut txn, table.id, partition.id);
            delete_partition_bucket_guard(&mut txn, table.id, partition);
        }
        txn.commit().await?;
        any_committed = true;
        catalog.reload_from(storage)?;
        for partition in expired {
            if partition.id != 0 {
                storage.mark_partition_dropped(partition.id)?;
                dropped += 1;
            }
        }
    }
    if any_committed {
        schema_generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    Ok(dropped)
}

pub struct Session {
    engine: Engine,
    config: SessionConfig,
    txn: Option<Transaction>,
    /// Proof token of a statement frame left behind when an execute future is
    /// dropped mid-statement. Repaired synchronously at the entry of the next
    /// session operation so partial writes can never become usable.
    pending_statement_frame: Option<trixdb_storage::StatementFrameToken>,
    /// Set when statement atomicity could not be proved. A poisoned session
    /// only accepts full rollback; everything else fails.
    poisoned: bool,
    sequence_currval: HashMap<(String, String), i64>,
    catalog_dirty: bool,
    /// Destructive schema generation captured when the current transaction
    /// began. A commit that finds the generation advanced must be rejected:
    /// the transaction's reads and writes were planned against object
    /// definitions — especially index coverage — that no longer describe the
    /// committed schema.
    txn_generation: u64,
    statement_cache: HashMap<String, Arc<ParsedStatement>>,
    query_usage_cache: HashMap<String, Arc<QueryColumnUsage>>,
    simple_plan_cache: HashMap<String, Arc<SimpleSelectPlan>>,
    instrumentation: crate::controls::PlanInstrumentation,
}

struct PreparedQuery<'a> {
    column_usage: Option<&'a QueryColumnUsage>,
    simple_plan: Option<Arc<SimpleSelectPlan>>,
    instr: &'a crate::controls::PlanInstrumentation,
}

impl Session {
    pub fn config(&self) -> &SessionConfig {
        &self.config
    }

    /// Replace this session's execution-path controls. Test-support only:
    /// controls force alternative execution paths whose results must be
    /// identical; they are diagnostics, not tuning knobs.
    #[cfg(feature = "test-support")]
    pub fn set_plan_controls(&mut self, controls: crate::controls::PlanControls) {
        self.instrumentation.controls = controls;
    }

    /// Current execution-path controls.
    #[cfg(feature = "test-support")]
    pub fn plan_controls(&self) -> crate::controls::PlanControls {
        self.instrumentation.controls
    }

    /// Counters of execution paths actually taken since the last reset.
    #[cfg(feature = "test-support")]
    pub fn plan_stats(&self) -> crate::controls::PlanStatsSnapshot {
        self.instrumentation.stats.snapshot()
    }

    /// Zero this session's execution counters.
    #[cfg(feature = "test-support")]
    pub fn reset_plan_stats(&mut self) {
        self.instrumentation.stats.reset();
    }

    fn parse_statement_cached(&mut self, sql: &str) -> Result<Arc<ParsedStatement>, DbError> {
        if self.instrumentation.controls.disable_cache {
            return Ok(Arc::new(parse_statement(sql, self.config.dialect)?));
        }
        if let Some(parsed) = self.statement_cache.get(sql) {
            self.instrumentation
                .stats
                .count(&self.instrumentation.stats.parse_cache_hits, 1);
            return Ok(Arc::clone(parsed));
        }
        let parsed = Arc::new(parse_statement(sql, self.config.dialect)?);
        if self.statement_cache.len() >= 256 {
            self.statement_cache.clear();
        }
        self.statement_cache
            .insert(sql.to_string(), Arc::clone(&parsed));
        Ok(parsed)
    }

    fn query_usage_cached(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
    ) -> Arc<QueryColumnUsage> {
        if self.instrumentation.controls.disable_cache {
            return Arc::new(analyze_query_column_usage(query, self.config.dialect));
        }
        if let Some(usage) = self.query_usage_cache.get(sql) {
            return Arc::clone(usage);
        }
        let usage = Arc::new(analyze_query_column_usage(query, self.config.dialect));
        if self.query_usage_cache.len() >= 256 {
            self.query_usage_cache.clear();
        }
        self.query_usage_cache
            .insert(sql.to_string(), Arc::clone(&usage));
        usage
    }

    fn simple_plan_cached(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
        layout: &crate::params::BindLayout,
    ) -> Option<Arc<SimpleSelectPlan>> {
        if self.instrumentation.controls.disable_cache || self.instrumentation.controls.generic_only
        {
            return None;
        }
        let generation = self.engine.inner.catalog.generation();
        if let Some(plan) = self.simple_plan_cache.get(sql) {
            if plan.catalog_generation == generation {
                self.instrumentation
                    .stats
                    .count(&self.instrumentation.stats.simple_plan_cache_hits, 1);
                return Some(Arc::clone(plan));
            }
            self.simple_plan_cache.remove(sql);
        }
        let plan = Arc::new(compile_simple_select(
            query,
            &self.engine.inner.catalog,
            &self.config,
            layout,
        )?);
        if self.simple_plan_cache.len() >= 256 {
            self.simple_plan_cache.clear();
        }
        self.simple_plan_cache
            .insert(sql.to_string(), Arc::clone(&plan));
        Some(plan)
    }

    fn ensure_txn(&mut self) -> Result<(), DbError> {
        if self.txn.is_none() {
            self.txn = Some(self.engine.inner.storage.begin()?);
            self.txn_generation = self
                .engine
                .inner
                .schema_generation
                .load(std::sync::atomic::Ordering::Acquire);
        }
        Ok(())
    }

    pub async fn execute(&mut self, sql: &str, binds: &[Value]) -> Result<ExecResult, DbError> {
        let statements = split_statements(sql)?;
        if statements.len() != 1 {
            return Err(DbError::Syntax(format!(
                "expected one SQL statement, got {}",
                statements.len()
            )));
        }
        self.repair_pending_statement()?;
        self.ensure_txn()?;
        // Parse once before sequence substitution so syntax errors do not
        // consume sequence values. CREATE TABLE is the important exception:
        // column defaults are stored as expression text and must remain
        // symbolic (`seq.NEXTVAL`) rather than being baked into a literal at
        // DDL time. Defaults are evaluated per inserted row by DML.
        let initially_parsed = self.parse_statement_cached(&statements[0])?;
        // Verify bind arity before any engine side effect — including sequence
        // number consumption and the implicit DDL commit. Extra values are
        // tolerated for wire-client compatibility; missing values are not.
        // The initial parse's layout is authoritative because the sequence
        // rewrite only substitutes literals and cannot add occurrences.
        if binds.len() < initially_parsed.bind_layout.arity {
            return Err(DbError::TypeMismatch(format!(
                "statement requires {} bind values, but only {} were supplied",
                initially_parsed.bind_layout.arity,
                binds.len()
            )));
        }
        // Non-finite floats cannot participate in any comparison domain and
        // are rejected at the bind boundary rather than leaking into storage,
        // keys or expression evaluation.
        if binds
            .iter()
            .any(|value| matches!(value, Value::Float64(v) if !v.is_finite()))
        {
            return Err(DbError::TypeMismatch(
                "non-finite FLOAT bind values are not supported".to_string(),
            ));
        }
        let is_create_table = matches!(initially_parsed.statement, Statement::CreateTable(_));
        let is_create_view = matches!(initially_parsed.statement, Statement::CreateView(_));
        let is_explain = matches!(initially_parsed.statement, Statement::Explain { .. });
        let parsed = if is_create_table || is_create_view || is_explain {
            initially_parsed
        } else if let Some(rewritten) = self.rewrite_sequence_references(&statements[0]).await? {
            Arc::new(parse_statement(&rewritten, self.config.dialect)?)
        } else {
            initially_parsed
        };

        // SQL transaction-control statements are session operations rather
        // than ordinary savepoint-wrapped work.
        match &parsed.statement {
            Statement::Commit { .. } => {
                self.commit().await?;
                return Ok(ExecResult::Affected(0));
            }
            Statement::Rollback { savepoint, .. } => {
                if let Some(name) = savepoint {
                    self.rollback_to_savepoint(&name.value).await?;
                } else {
                    self.rollback().await?;
                }
                return Ok(ExecResult::Affected(0));
            }
            Statement::Savepoint { name } => {
                self.savepoint(&name.value).await?;
                return Ok(ExecResult::Affected(0));
            }
            Statement::ReleaseSavepoint { name } => {
                let txn = self.txn.as_mut().ok_or_else(|| {
                    DbError::Constraint(format!("savepoint {} does not exist", name.value))
                })?;
                txn.release_savepoint(&name.value)?;
                return Ok(ExecResult::Affected(0));
            }
            _ => {}
        }

        // Oracle DDL performs an implicit commit before and after the DDL
        // statement. Start the DDL in a fresh transaction so a later rollback
        // cannot remove the object just created.
        let is_ddl = matches!(
            parsed.statement,
            Statement::CreateTable(_)
                | Statement::CreateView(_)
                | Statement::CreateIndex(_)
                | Statement::CreateSequence { .. }
                | Statement::Drop { .. }
                | Statement::AlterTable(_)
                | Statement::Truncate(_)
        );
        if is_ddl {
            // Oracle implicit pre-commit of preceding user work. This is a
            // normal DML commit: shared admission and staleness validation
            // apply to it.
            self.commit().await?;
        }
        // Destructive DDL holds exclusive schema admission across the fresh
        // snapshot, the whole build/backfill and the publishing commit. No
        // row write can commit in that window, so the backfill snapshot is
        // complete at publication time; no second DDL can interleave either.
        let schema_admission = self.engine.inner.schema_admission.clone();
        let _schema_write = if is_ddl {
            Some(schema_admission.write().await)
        } else {
            None
        };
        if is_ddl {
            self.ensure_txn()?;
            self.catalog_dirty = true;
        }

        let query_usage = match &parsed.statement {
            Statement::Query(query) => Some(self.query_usage_cached(&statements[0], query)),
            _ => None,
        };
        let simple_plan = match &parsed.statement {
            Statement::Query(query) => {
                self.simple_plan_cached(&statements[0], query, &parsed.bind_layout)
            }
            _ => None,
        };

        let frame_token = self
            .txn
            .as_mut()
            .expect("transaction ensured")
            .push_statement_frame();
        // Record the in-flight frame so a dropped execute future is repaired
        // at the entry of the next session operation: partial writes of a
        // cancelled statement must never become usable.
        self.pending_statement_frame = Some(frame_token);
        // A transaction older than the current destructive schema generation
        // can never commit, but its reads must still be correct: index entries
        // written by the DDL are invisible in its snapshot, so probing those
        // indexes would silently miss rows. Force base-table scans — which
        // read only snapshot-visible base rows — for the rest of the
        // transaction. The commit-time validation rejects it regardless.
        let stale_txn = self.txn_generation
            != self
                .engine
                .inner
                .schema_generation
                .load(std::sync::atomic::Ordering::Acquire);
        let saved_controls = self.instrumentation.controls;
        if stale_txn {
            self.instrumentation.controls.force_base_scan = true;
        }
        let result = {
            let txn = self.txn.as_mut().expect("transaction ensured");
            let sequence_currval = &mut self.sequence_currval;
            Self::execute_statement(
                &self.engine,
                &self.config,
                txn,
                sequence_currval,
                &parsed,
                binds,
                PreparedQuery {
                    column_usage: query_usage.as_deref(),
                    simple_plan,
                    instr: &self.instrumentation,
                },
            )
            .await
        };
        self.instrumentation.controls = saved_controls;
        self.pending_statement_frame = None;
        let txn = self.txn.as_mut().expect("transaction ensured");
        match result {
            Ok((result, physical_partitions)) => {
                if let Err(error) = txn.commit_statement_frame(frame_token) {
                    self.poisoned = true;
                    return Err(error);
                }
                if is_ddl || self.config.autocommit {
                    self.commit().await?;
                    // Physical unlinking is deliberately post-commit. If the
                    // catalog-removal commit fails, these files still belong to
                    // the surviving catalog object and must not be touched.
                    for partition in physical_partitions {
                        if let Err(error) =
                            self.engine.inner.storage.mark_partition_dropped(partition)
                        {
                            tracing::warn!(
                                partition,
                                %error,
                                "committed DROP could not unlink a physical partition"
                            );
                        }
                    }
                }
                Ok(result)
            }
            Err(error) => match txn.rollback_statement_frame(frame_token) {
                Ok(()) => Err(error),
                Err(undo_error) => {
                    // Statement atomicity cannot be proved; the session must
                    // not continue applying writes on top of unknown state.
                    self.poisoned = true;
                    Err(undo_error)
                }
            },
        }
    }

    /// Repair a statement frame left behind by a cancelled execution and
    /// enforce the poisoned-session contract. Runs synchronously at the entry
    /// of every session operation so no partial write can be observed or
    /// committed, regardless of how the previous future was dropped.
    fn repair_pending_statement(&mut self) -> Result<(), DbError> {
        if self.poisoned {
            return Err(DbError::Internal(
                "session is poisoned because statement atomicity could not be proved;                  roll back the transaction before continuing"
                    .into(),
            ));
        }
        if let Some(token) = self.pending_statement_frame.take()
            && let Some(txn) = self.txn.as_mut()
            && let Err(error) = txn.rollback_statement_frame(token)
        {
            self.poisoned = true;
            return Err(error);
        }
        Ok(())
    }

    async fn execute_statement(
        engine: &Engine,
        config: &SessionConfig,
        txn: &mut Transaction,
        sequence_currval: &mut HashMap<(String, String), i64>,
        parsed: &ParsedStatement,
        binds: &[Value],
        prepared_query: PreparedQuery<'_>,
    ) -> Result<(ExecResult, Vec<u64>), DbError> {
        match &parsed.statement {
            Statement::Query(query) => {
                let instr = prepared_query.instr;
                if let Some(plan) = prepared_query.simple_plan
                    && plan.catalog_generation == engine.inner.catalog.generation()
                {
                    instr.stats.count(&instr.stats.simple_selects, 1);
                    let (schema, rows) = execute_simple_select(
                        &plan,
                        txn,
                        engine.inner.catalog.as_ref(),
                        config,
                        binds,
                        Some(instr),
                    )?;
                    return Ok((ExecResult::Rows(QueryResult::new(schema, rows)), Vec::new()));
                }
                instr.stats.count(&instr.stats.generic_selects, 1);
                let ctx = ReadContext {
                    txn,
                    catalog: engine.inner.catalog.as_ref(),
                    config,
                    binds,
                    layout: &parsed.bind_layout,
                    partition_trace: None,
                    explain_only: false,
                    view_path: &[],
                    instr: Some(instr),
                };
                let plan = if let Some(usage) = prepared_query.column_usage {
                    plan_query_with_column_usage(query, &ctx, usage)?
                } else {
                    plan_query(query, &ctx)?
                };
                let (schema, rows) = collect(plan)?;
                Ok((ExecResult::Rows(QueryResult::new(schema, rows)), Vec::new()))
            }
            Statement::Explain {
                analyze,
                verbose: _,
                query_plan: _,
                estimate,
                statement,
                format,
                options,
                ..
            } => {
                if *analyze || *estimate || format.is_some() || options.is_some() {
                    return Err(DbError::Unsupported(
                        "EXPLAIN ANALYZE/ESTIMATE and output formats are not supported".into(),
                    ));
                }
                let Statement::Query(query) = statement.as_ref() else {
                    return Err(DbError::Unsupported(
                        "EXPLAIN currently supports SELECT queries".into(),
                    ));
                };
                let trace = std::sync::Mutex::new(Vec::new());
                {
                    let ctx = ReadContext {
                        txn,
                        catalog: engine.inner.catalog.as_ref(),
                        config,
                        binds,
                        layout: &parsed.bind_layout,
                        partition_trace: Some(&trace),
                        explain_only: true,
                        view_path: &[],
                        instr: Some(prepared_query.instr),
                    };
                    // Build and validate the ordinary physical plan, including
                    // access-path selection and pruning, but do not pull rows.
                    drop(plan_query(query, &ctx)?);
                }
                let trace = trace
                    .into_inner()
                    .unwrap_or_else(|error| error.into_inner());
                let mut lines = vec!["TRIXDB QUERY PLAN".to_string()];
                if trace.is_empty() {
                    lines.push("NO PHYSICAL TABLE SCAN".to_string());
                }
                for scan in trace {
                    let names = if scan.selected_partition_names.is_empty() {
                        "<none>".to_string()
                    } else {
                        scan.selected_partition_names.join(",")
                    };
                    lines.push(format!(
                        "PARTITION SCAN table={}.{} selected_partitions={} total_partitions={} partitions={}",
                        scan.schema,
                        scan.table,
                        scan.selected_partitions,
                        scan.total_partitions,
                        names
                    ));
                }
                let rows = lines
                    .into_iter()
                    .map(|line| Row::new(vec![Value::Varchar(line)]))
                    .collect();
                Ok((
                    ExecResult::Rows(QueryResult::new(
                        vec![ColumnMeta::new(
                            "PLAN_OUTPUT",
                            DataType::Varchar {
                                max_len: Some(4000),
                            },
                            false,
                        )],
                        rows,
                    )),
                    Vec::new(),
                ))
            }
            Statement::Insert(statement) => {
                let affected = insert(
                    txn,
                    &engine.inner.storage,
                    engine.inner.catalog.as_ref(),
                    config,
                    crate::params::BindInputs::new(binds, &parsed.bind_layout),
                    statement,
                    sequence_currval,
                )
                .await?;
                Ok((ExecResult::Affected(affected), Vec::new()))
            }
            Statement::Update(statement) => {
                let affected = update(
                    txn,
                    &engine.inner.storage,
                    engine.inner.catalog.as_ref(),
                    config,
                    crate::params::BindInputs::new(binds, &parsed.bind_layout),
                    statement,
                )
                .await?;
                Ok((ExecResult::Affected(affected), Vec::new()))
            }
            Statement::Delete(statement) => {
                let affected = delete(
                    txn,
                    engine.inner.catalog.as_ref(),
                    config,
                    crate::params::BindInputs::new(binds, &parsed.bind_layout),
                    statement,
                )?;
                Ok((ExecResult::Affected(affected), Vec::new()))
            }
            Statement::CreateTable(create) => {
                create_table(
                    txn,
                    &engine.inner.storage,
                    engine.inner.catalog.as_ref(),
                    config,
                    create,
                    parsed.partition_clause.as_ref(),
                )
                .await?;
                // The cache is rebuilt from committed catalog state after the
                // implicit DDL commit. Installing objects here would expose
                // them before commit and risk phantoms if commit failed.
                Ok((ExecResult::Affected(0), Vec::new()))
            }
            Statement::CreateView(create) => {
                create_view(
                    txn,
                    &engine.inner.storage,
                    engine.inner.catalog.as_ref(),
                    config,
                    create,
                )
                .await?;
                Ok((ExecResult::Affected(0), Vec::new()))
            }
            Statement::CreateIndex(create) => {
                create_index(
                    txn,
                    engine.inner.catalog.as_ref(),
                    config,
                    create,
                    engine.inner.unique_build_budget,
                )?;
                Ok((ExecResult::Affected(0), Vec::new()))
            }
            Statement::CreateSequence {
                temporary,
                if_not_exists,
                name,
                data_type,
                sequence_options,
                owned_by,
            } => {
                create_sequence(
                    txn,
                    &engine.inner.storage,
                    engine.inner.catalog.as_ref(),
                    config,
                    *temporary,
                    *if_not_exists,
                    name,
                    data_type.as_ref(),
                    sequence_options,
                    owned_by.as_ref(),
                )
                .await?;
                Ok((ExecResult::Affected(0), Vec::new()))
            }
            Statement::Drop {
                object_type,
                if_exists,
                names,
                ..
            } => {
                let dropped = drop_object(
                    txn,
                    engine.inner.catalog.as_ref(),
                    config,
                    object_type,
                    *if_exists,
                    names,
                )?;
                let physical_partitions = dropped
                    .iter()
                    .flat_map(|object| object.physical_partitions.iter().copied())
                    .collect();
                Ok((ExecResult::Affected(0), physical_partitions))
            }
            Statement::AlterTable(alter) => {
                if alter.operations.len() != 1 {
                    return Err(DbError::Unsupported(
                        "ALTER TABLE supports one partition operation at a time".into(),
                    ));
                }
                match &alter.operations[0] {
                    sqlparser::ast::AlterTableOperation::DropPartitions {
                        partitions,
                        if_exists,
                    } => {
                        let physical_partitions = drop_table_partitions(
                            txn,
                            engine.inner.catalog.as_ref(),
                            config,
                            &alter.name,
                            partitions,
                            *if_exists,
                        )?;
                        Ok((ExecResult::Affected(0), physical_partitions))
                    }
                    other => Err(DbError::Unsupported(format!(
                        "unsupported ALTER TABLE operation `{other}`"
                    ))),
                }
            }
            Statement::Truncate(truncate) => {
                if truncate.table_names.len() != 1
                    || truncate.table_names[0].only
                    || truncate.table_names[0].has_asterisk
                {
                    return Err(DbError::Unsupported(
                        "TRUNCATE supports exactly one plain table name".into(),
                    ));
                }
                let affected = truncate_table_partitions(
                    txn,
                    engine.inner.catalog.as_ref(),
                    config,
                    &truncate.table_names[0].name,
                    truncate.partitions.as_deref(),
                )?;
                Ok((ExecResult::Affected(affected), Vec::new()))
            }
            other => Err(DbError::Unsupported(format!(
                "unsupported SQL statement `{other}`"
            ))),
        }
    }

    pub async fn commit(&mut self) -> Result<(), DbError> {
        self.repair_pending_statement()?;
        let catalog_dirty = self.catalog_dirty;
        let Some(txn) = self.txn.take() else {
            self.catalog_dirty = false;
            return Ok(());
        };
        let has_work =
            !txn.context().write_buf.is_empty() || !txn.context().conflict_keys.is_empty();
        if catalog_dirty {
            // This commit publishes DDL. The caller already holds exclusive
            // schema admission for the whole statement, so no generation
            // recheck is needed; the generation advances only after a
            // successful commit, still under that admission.
            txn.commit().await?;
            self.catalog_dirty = false;
            self.engine
                .inner
                .catalog
                .reload_from(&self.engine.inner.storage)?;
            self.engine
                .inner
                .schema_generation
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            return Ok(());
        }
        if !has_work {
            // Read-only transactions carry nothing a schema change could
            // invalidate; their commit is a no-op at the coordinator.
            txn.commit().await?;
            return Ok(());
        }
        // Shared admission across recheck and publication: DDL cannot slip a
        // destructive schema change between the validation and the apply.
        let _admission = self.engine.inner.schema_admission.read().await;
        let current = self
            .engine
            .inner
            .schema_generation
            .load(std::sync::atomic::Ordering::Acquire);
        if current != self.txn_generation {
            // Stale writer: reads and writes were shaped by object definitions
            // a destructive DDL replaced. Discard the buffer; a fresh
            // transaction replays against the live schema.
            txn.rollback();
            return Err(DbError::SerializationConflict);
        }
        txn.commit().await?;
        Ok(())
    }

    pub async fn rollback(&mut self) -> Result<(), DbError> {
        self.pending_statement_frame = None;
        self.poisoned = false;
        // Clear the DDL marker too: it must never leak into a later
        // transaction and skip its staleness validation.
        self.catalog_dirty = false;
        if let Some(txn) = self.txn.take() {
            txn.rollback();
        }
        self.engine
            .inner
            .catalog
            .reload_from(&self.engine.inner.storage)?;
        Ok(())
    }

    pub async fn savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.repair_pending_statement()?;
        self.ensure_txn()?;
        self.txn
            .as_mut()
            .expect("transaction ensured")
            .savepoint(name);
        Ok(())
    }

    pub async fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.repair_pending_statement()?;
        self.ensure_txn()?;
        self.txn
            .as_mut()
            .expect("transaction ensured")
            .rollback_to_savepoint(name)?;
        // Savepoint rollback can undo DDL writes in the transaction buffer.
        // Rebuilding the committed cache and then re-adding cache-only objects
        // is intentionally conservative; statement-level use never performs DDL.
        Ok(())
    }

    /// Substitute sequence pseudocolumns visible in the SQL text.
    ///
    /// Architectural limitation: `expr.rs`/`planner.rs` do not yet have a
    /// row-evaluated sequence expression node, so one lexical reference is
    /// substituted once per statement. Consequently `SELECT seq.NEXTVAL FROM
    /// multi_row_table` produces one value for the whole projection rather
    /// than incrementing per row. Fixing that requires planner/expression
    /// ownership outside this module; per-row sequence *defaults* are already
    /// handled in DML because defaults are evaluated while materializing each
    /// inserted row.
    async fn rewrite_sequence_references(&mut self, sql: &str) -> Result<Option<String>, DbError> {
        if !contains_ascii_case_insensitive(sql.as_bytes(), b"nextval")
            && !contains_ascii_case_insensitive(sql.as_bytes(), b"currval")
        {
            return Ok(None);
        }
        let bytes = sql.as_bytes();
        let mut out = String::with_capacity(sql.len());
        let mut i = 0usize;
        let mut single = false;
        let mut line_comment = false;
        let mut block_comment = false;
        while i < bytes.len() {
            let byte = bytes[i];
            if line_comment {
                let width = push_sql_char_at(&mut out, sql, i);
                if byte == b'\n' {
                    line_comment = false;
                }
                i += width;
                continue;
            }
            if block_comment {
                if byte == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    out.push('*');
                    out.push('/');
                    i += 2;
                    block_comment = false;
                } else {
                    i += push_sql_char_at(&mut out, sql, i);
                }
                continue;
            }
            if single {
                if byte == b'\'' {
                    out.push('\'');
                    if bytes.get(i + 1) == Some(&b'\'') {
                        out.push('\'');
                        i += 2;
                    } else {
                        i += 1;
                        single = false;
                    }
                } else {
                    i += push_sql_char_at(&mut out, sql, i);
                }
                continue;
            }
            if byte == b'\''
                || (byte == b'N' && bytes.get(i + 1) == Some(&b'\''))
                || (byte == b'n' && bytes.get(i + 1) == Some(&b'\''))
            {
                single = true;
                out.push(byte as char);
                i += 1;
                continue;
            }
            if byte == b'-' && bytes.get(i + 1) == Some(&b'-') {
                line_comment = true;
                out.push('-');
                out.push('-');
                i += 2;
                continue;
            }
            if byte == b'/' && bytes.get(i + 1) == Some(&b'*') {
                block_comment = true;
                out.push('/');
                out.push('*');
                i += 2;
                continue;
            }
            if (is_ident_start(byte) || byte == b'"')
                && let Some((end, parts)) = parse_identifier_chain(sql, i, self.config.dialect)
            {
                if parts.len() >= 2
                    && matches!(
                        parts.last().map(String::as_str),
                        Some("NEXTVAL" | "CURRVAL")
                    )
                {
                    let terminal = parts.last().expect("len checked").as_str();
                    let sequence_parts = &parts[..parts.len() - 1];
                    let value = self
                        .evaluate_sequence_reference(sequence_parts, terminal)
                        .await?;
                    out.push_str(&value.to_string());
                } else {
                    out.push_str(&sql[i..end]);
                }
                i = end;
                continue;
            }
            i += push_sql_char_at(&mut out, sql, i);
        }
        Ok(Some(out))
    }

    async fn evaluate_sequence_reference(
        &mut self,
        parts: &[String],
        terminal: &str,
    ) -> Result<i64, DbError> {
        let (schema, name) = match parts {
            [name] => (self.config.schema.clone(), name.clone()),
            [schema, name] => (schema.clone(), name.clone()),
            _ => {
                return Err(DbError::Unsupported(
                    "sequence references support at most schema.sequence".into(),
                ));
            }
        };
        let sequence = self
            .engine
            .inner
            .catalog
            .sequence(&schema, &name)
            .ok_or_else(|| DbError::TableNotFound(format!("sequence {schema}.{name}")))?;
        if terminal == "CURRVAL" {
            return self
                .sequence_currval
                .get(&(schema, name))
                .copied()
                .ok_or_else(|| {
                    DbError::Constraint(format!(
                        "CURRVAL before NEXTVAL for sequence {}",
                        sequence.name
                    ))
                });
        }
        // Sequence state is intentionally not touched through `self.txn`. The
        // allocation commits independently before the SQL statement runs, so
        // rollback/savepoint rollback/statement failure cannot return values
        // to the sequence and user transactions never carry the sequence key
        // in their OCC write sets.
        let value = next_sequence_value_committed(&self.engine.inner.storage, &sequence).await?;
        self.sequence_currval.insert((schema, name), value);
        Ok(value)
    }
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    needle.len() <= haystack.len()
        && haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$' | b'#')
}

fn is_ident_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'#')
}

fn parse_identifier_chain(
    sql: &str,
    start: usize,
    dialect: Dialect,
) -> Option<(usize, Vec<String>)> {
    let bytes = sql.as_bytes();
    let mut pos = start;
    let mut parts = Vec::new();
    loop {
        pos = skip_ascii_ws(bytes, pos);
        let (next, part) = parse_one_identifier(sql, pos, dialect)?;
        parts.push(part);
        pos = skip_ascii_ws(bytes, next);
        if bytes.get(pos) == Some(&b'.') {
            pos += 1;
            continue;
        }
        return Some((pos, parts));
    }
}

fn parse_one_identifier(sql: &str, pos: usize, dialect: Dialect) -> Option<(usize, String)> {
    let bytes = sql.as_bytes();
    if bytes.get(pos) == Some(&b'"') {
        let mut cursor = pos + 1;
        let mut value = String::new();
        while cursor < bytes.len() {
            if bytes[cursor] == b'"' {
                if bytes.get(cursor + 1) == Some(&b'"') {
                    value.push('"');
                    cursor += 2;
                } else {
                    return Some((cursor + 1, value));
                }
            } else {
                cursor += push_sql_char_at(&mut value, sql, cursor);
            }
        }
        return None;
    }
    if !bytes.get(pos).copied().is_some_and(is_ident_start) {
        return None;
    }
    let mut end = pos + 1;
    while bytes.get(end).copied().is_some_and(is_ident_continue) {
        end += 1;
    }
    let raw = &sql[pos..end];
    let normalized = match dialect {
        Dialect::Oracle => raw.to_uppercase(),
        Dialect::MySql => raw.to_lowercase(),
    };
    Some((end, normalized))
}

/// Copy one UTF-8 scalar at a byte position and return its byte width. The
/// scanner only inspects ASCII syntax bytes, but SQL text and quoted
/// identifiers may contain arbitrary Unicode; copying raw bytes through
/// `byte as char` would mojibake every non-ASCII sequence.
fn push_sql_char_at(out: &mut String, sql: &str, pos: usize) -> usize {
    let ch = sql[pos..]
        .chars()
        .next()
        .expect("byte position is within valid UTF-8 SQL");
    out.push(ch);
    ch.len_utf8()
}

fn skip_ascii_ws(bytes: &[u8], mut pos: usize) -> usize {
    while bytes.get(pos).is_some_and(u8::is_ascii_whitespace) {
        pos += 1;
    }
    pos
}

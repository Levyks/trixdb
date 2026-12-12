use std::path::Path;

use anyhow::{Context, Result, anyhow};

#[derive(Clone, Debug)]
pub struct AccountRow {
    pub id: i64,
    pub branch: i64,
    pub balance_cents: i64,
    pub name: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct QueryOutcome {
    pub rows: u64,
    pub checksum: u64,
}

impl QueryOutcome {
    pub fn absorb(&mut self, other: QueryOutcome) {
        self.rows += other.rows;
        self.checksum = combine_checksum(self.checksum, other.checksum);
    }
}

pub fn combine_checksum(left: u64, right: u64) -> u64 {
    left.wrapping_mul(1_099_511_628_211)
        .wrapping_add(right)
        .rotate_left(7)
}

pub fn row_checksum(parts: &[u64]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for part in parts {
        hash ^= *part;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub trait BenchEngine {
    fn name(&self) -> &'static str;
    fn notes(&self) -> &'static str {
        ""
    }
    fn setup(&mut self) -> Result<()>;
    fn begin(&mut self) -> Result<()>;
    fn commit(&mut self) -> Result<()>;
    fn checkpoint(&mut self) -> Result<()> {
        Ok(())
    }

    fn insert_account(&mut self, row: &AccountRow) -> Result<u64>;
    fn insert_audit(&mut self, id: i64, account_id: i64, amount_cents: i64) -> Result<u64>;
    fn update_balance(&mut self, id: i64, delta_cents: i64) -> Result<u64>;
    fn point_select(&mut self, id: i64) -> Result<QueryOutcome>;
    fn range_scan(&mut self, start_id: i64, end_id: i64) -> Result<QueryOutcome>;
    fn branch_scan(&mut self, branch: i64) -> Result<QueryOutcome>;
    fn aggregate_accounts(&mut self) -> Result<QueryOutcome>;
    fn join_audit_count(&mut self, branch: i64) -> Result<QueryOutcome>;
}

const CREATE_ACCOUNTS: &str = "CREATE TABLE bench_accounts (
    id INTEGER PRIMARY KEY,
    branch INTEGER NOT NULL,
    balance_cents INTEGER NOT NULL,
    name TEXT NOT NULL
)";
const CREATE_AUDIT: &str = "CREATE TABLE bench_audit (
    id INTEGER PRIMARY KEY,
    account_id INTEGER NOT NULL,
    amount_cents INTEGER NOT NULL
)";
const CREATE_BRANCH_INDEX: &str = "CREATE INDEX idx_accounts_branch ON bench_accounts(branch)";
const CREATE_AUDIT_ACCOUNT_INDEX: &str =
    "CREATE INDEX idx_audit_account ON bench_audit(account_id)";

fn setup_sql() -> [&'static str; 4] {
    [
        CREATE_ACCOUNTS,
        CREATE_AUDIT,
        CREATE_BRANCH_INDEX,
        CREATE_AUDIT_ACCOUNT_INDEX,
    ]
}

fn validate_affected(affected: u64) -> Result<u64> {
    if affected == 0 {
        Err(anyhow!("statement affected zero rows"))
    } else {
        Ok(affected)
    }
}

// ---------- trixdb ----------

struct TrixdbEngine {
    runtime: tokio::runtime::Runtime,
    session: trixdb::Session,
    name: &'static str,
}

impl TrixdbEngine {
    fn new(
        memory: bool,
        path: Option<&Path>,
        durability: trixdb::storage::RedbDurability,
        name: &'static str,
    ) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .context("build trixdb benchmark runtime")?;
        let options = trixdb::EngineOptions {
            retention_janitor_interval: None,
            redb_durability: durability,
        };
        let db = if memory {
            trixdb::Database::in_memory_with_options(options)
        } else {
            trixdb::Database::open_with_options(path.expect("persistent trixdb path"), options)
        }
        .map_err(|error| anyhow!(error.to_string()))?;
        let session = db.oracle_session();
        Ok(Self {
            runtime,
            session,
            name,
        })
    }

    fn execute(&mut self, sql: &str, binds: &[trixdb::Value]) -> Result<trixdb::ExecResult> {
        let runtime = &self.runtime;
        runtime
            .block_on(self.session.execute(sql, binds))
            .map_err(|error| anyhow!(error.to_string()))
    }

    fn execute_outcome(&mut self, sql: &str, binds: &[trixdb::Value]) -> Result<QueryOutcome> {
        match self.execute(sql, binds)? {
            trixdb::ExecResult::Rows(mut rows) => {
                let mut outcome = QueryOutcome::default();
                while let Some(row) = rows
                    .next_row()
                    .map_err(|error| anyhow!(error.to_string()))?
                {
                    outcome.rows += 1;
                    let parts = row
                        .values
                        .iter()
                        .map(trix_value_checksum)
                        .collect::<Vec<_>>();
                    outcome.checksum = combine_checksum(outcome.checksum, row_checksum(&parts));
                }
                Ok(outcome)
            }
            trixdb::ExecResult::Affected(count) => Ok(QueryOutcome {
                rows: count,
                checksum: count,
            }),
        }
    }
}

fn trix_value_checksum(value: &trixdb::Value) -> u64 {
    match value {
        trixdb::Value::Null => 0,
        trixdb::Value::Bool(v) => u64::from(*v),
        trixdb::Value::Int64(v) => *v as u64,
        trixdb::Value::Float64(v) => *v as u64,
        trixdb::Value::Decimal(v) => v.mantissa() as u64,
        trixdb::Value::Varchar(v) => v.len() as u64,
        trixdb::Value::Timestamp(v) => *v as u64,
        trixdb::Value::Bytes(v) => v.len() as u64,
    }
}

impl BenchEngine for TrixdbEngine {
    fn name(&self) -> &'static str {
        self.name
    }

    fn notes(&self) -> &'static str {
        "Oracle session; constant SQL with positional binds; implicit transactions"
    }

    fn setup(&mut self) -> Result<()> {
        for sql in setup_sql() {
            self.execute(sql, &[])?;
        }
        Ok(())
    }

    fn begin(&mut self) -> Result<()> {
        // Embedded trixdb sessions start a transaction lazily at the first statement.
        Ok(())
    }

    fn commit(&mut self) -> Result<()> {
        self.execute("COMMIT", &[])?;
        Ok(())
    }

    fn insert_account(&mut self, row: &AccountRow) -> Result<u64> {
        let outcome = self.execute_outcome(
            "INSERT INTO bench_accounts(id, branch, balance_cents, name) VALUES ($1, $2, $3, $4)",
            &[
                trixdb::Value::Int64(row.id),
                trixdb::Value::Int64(row.branch),
                trixdb::Value::Int64(row.balance_cents),
                trixdb::Value::Varchar(row.name.clone()),
            ],
        )?;
        validate_affected(outcome.rows)
    }

    fn insert_audit(&mut self, id: i64, account_id: i64, amount_cents: i64) -> Result<u64> {
        let outcome = self.execute_outcome(
            "INSERT INTO bench_audit(id, account_id, amount_cents) VALUES ($1, $2, $3)",
            &[
                trixdb::Value::Int64(id),
                trixdb::Value::Int64(account_id),
                trixdb::Value::Int64(amount_cents),
            ],
        )?;
        validate_affected(outcome.rows)
    }

    fn update_balance(&mut self, id: i64, delta_cents: i64) -> Result<u64> {
        let outcome = self.execute_outcome(
            "UPDATE bench_accounts SET balance_cents = balance_cents + $1 WHERE id = $2",
            &[trixdb::Value::Int64(delta_cents), trixdb::Value::Int64(id)],
        )?;
        validate_affected(outcome.rows)
    }

    fn point_select(&mut self, id: i64) -> Result<QueryOutcome> {
        self.execute_outcome(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id = $1",
            &[trixdb::Value::Int64(id)],
        )
    }

    fn range_scan(&mut self, start_id: i64, end_id: i64) -> Result<QueryOutcome> {
        self.execute_outcome(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id >= $1 AND id < $2 ORDER BY id",
            &[trixdb::Value::Int64(start_id), trixdb::Value::Int64(end_id)],
        )
    }

    fn branch_scan(&mut self, branch: i64) -> Result<QueryOutcome> {
        self.execute_outcome(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE branch = $1",
            &[trixdb::Value::Int64(branch)],
        )
    }

    fn aggregate_accounts(&mut self) -> Result<QueryOutcome> {
        self.execute_outcome(
            "SELECT branch, COUNT(*), SUM(balance_cents) FROM bench_accounts GROUP BY branch ORDER BY branch",
            &[],
        )
    }

    fn join_audit_count(&mut self, branch: i64) -> Result<QueryOutcome> {
        self.execute_outcome(
            "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = $1",
            &[trixdb::Value::Int64(branch)],
        )
    }
}

// ---------- SQLite ----------

struct SqliteEngine {
    conn: rusqlite::Connection,
    memory: bool,
}

impl SqliteEngine {
    fn new(memory: bool, path: Option<&Path>) -> Result<Self> {
        let conn = if memory {
            rusqlite::Connection::open_in_memory()
        } else {
            rusqlite::Connection::open(path.expect("sqlite path"))
        }
        .context("open sqlite benchmark database")?;
        if !memory {
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 PRAGMA temp_store = MEMORY;
                 PRAGMA cache_size = -65536;",
            )
            .context("configure sqlite")?;
        } else {
            conn.execute_batch("PRAGMA temp_store = MEMORY; PRAGMA cache_size = -65536;")
                .context("configure sqlite memory database")?;
        }
        Ok(Self { conn, memory })
    }

    fn query_outcome(&mut self, sql: &str, params: impl rusqlite::Params) -> Result<QueryOutcome> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows = stmt.query(params)?;
        let mut outcome = QueryOutcome::default();
        while let Some(row) = rows.next()? {
            outcome.rows += 1;
            let width = row.as_ref().column_count();
            let mut parts = Vec::with_capacity(width);
            for index in 0..width {
                let value: rusqlite::types::Value = row.get(index)?;
                parts.push(sqlite_value_checksum(&value));
            }
            outcome.checksum = combine_checksum(outcome.checksum, row_checksum(&parts));
        }
        Ok(outcome)
    }
}

fn sqlite_value_checksum(value: &rusqlite::types::Value) -> u64 {
    match value {
        rusqlite::types::Value::Null => 0,
        rusqlite::types::Value::Integer(v) => *v as u64,
        rusqlite::types::Value::Real(v) => *v as u64,
        rusqlite::types::Value::Text(v) => v.len() as u64,
        rusqlite::types::Value::Blob(v) => v.len() as u64,
    }
}

impl BenchEngine for SqliteEngine {
    fn name(&self) -> &'static str {
        if self.memory {
            "sqlite-memory"
        } else {
            "sqlite-file"
        }
    }

    fn notes(&self) -> &'static str {
        if self.memory {
            "in-memory SQLite; cached prepared statements"
        } else {
            "file SQLite; WAL; synchronous=NORMAL; cached prepared statements"
        }
    }

    fn setup(&mut self) -> Result<()> {
        for sql in setup_sql() {
            self.conn.execute_batch(sql)?;
        }
        Ok(())
    }

    fn begin(&mut self) -> Result<()> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        Ok(())
    }

    fn commit(&mut self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        Ok(())
    }

    fn checkpoint(&mut self) -> Result<()> {
        if !self.memory {
            let _: i64 = self
                .conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
                .unwrap_or(0);
        }
        Ok(())
    }

    fn insert_account(&mut self, row: &AccountRow) -> Result<u64> {
        let affected = self
            .conn
            .prepare_cached(
                "INSERT INTO bench_accounts(id, branch, balance_cents, name) VALUES ($1, $2, $3, $4)",
            )?
            .execute(rusqlite::params![
                row.id,
                row.branch,
                row.balance_cents,
                row.name
            ])? as u64;
        validate_affected(affected)
    }

    fn insert_audit(&mut self, id: i64, account_id: i64, amount_cents: i64) -> Result<u64> {
        let affected =
            self.conn
                .prepare_cached(
                    "INSERT INTO bench_audit(id, account_id, amount_cents) VALUES ($1, $2, $3)",
                )?
                .execute(rusqlite::params![id, account_id, amount_cents])? as u64;
        validate_affected(affected)
    }

    fn update_balance(&mut self, id: i64, delta_cents: i64) -> Result<u64> {
        let affected = self
            .conn
            .prepare_cached(
                "UPDATE bench_accounts SET balance_cents = balance_cents + $1 WHERE id = $2",
            )?
            .execute(rusqlite::params![delta_cents, id])? as u64;
        validate_affected(affected)
    }

    fn point_select(&mut self, id: i64) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id = $1",
            rusqlite::params![id],
        )
    }

    fn range_scan(&mut self, start_id: i64, end_id: i64) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id >= $1 AND id < $2 ORDER BY id",
            rusqlite::params![start_id, end_id],
        )
    }

    fn branch_scan(&mut self, branch: i64) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE branch = $1",
            rusqlite::params![branch],
        )
    }

    fn aggregate_accounts(&mut self) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT branch, COUNT(*), SUM(balance_cents) FROM bench_accounts GROUP BY branch ORDER BY branch",
            [],
        )
    }

    fn join_audit_count(&mut self, branch: i64) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = $1",
            rusqlite::params![branch],
        )
    }
}

// ---------- GlueSQL ----------

struct GlueEngine<S>
where
    S: gluesql::core::store::GStore
        + gluesql::core::store::GStoreMut
        + gluesql::core::store::Planner,
{
    glue: gluesql::core::prelude::Glue<S>,
    memory: bool,
    name: &'static str,
}

impl<S> GlueEngine<S>
where
    S: gluesql::core::store::GStore
        + gluesql::core::store::GStoreMut
        + gluesql::core::store::Planner,
{
    fn new(storage: S, memory: bool, name: &'static str) -> Self {
        Self {
            glue: gluesql::core::prelude::Glue::new(storage),
            memory,
            name,
        }
    }

    fn execute_params(
        &mut self,
        sql: &str,
        params: Vec<gluesql::core::prelude::ParamLiteral>,
    ) -> Result<Vec<gluesql::core::prelude::Payload>> {
        self.glue
            .execute_with_params(sql, params)
            .map_err(|error| anyhow!(error.to_string()))
    }

    fn query_outcome(
        &mut self,
        sql: &str,
        params: Vec<gluesql::core::prelude::ParamLiteral>,
    ) -> Result<QueryOutcome> {
        let payloads = self.execute_params(sql, params)?;
        let mut outcome = QueryOutcome::default();
        for payload in payloads {
            if let gluesql::core::prelude::Payload::Select { rows, .. } = payload {
                for row in rows {
                    outcome.rows += 1;
                    let parts = row.iter().map(glue_value_checksum).collect::<Vec<_>>();
                    outcome.checksum = combine_checksum(outcome.checksum, row_checksum(&parts));
                }
            }
        }
        Ok(outcome)
    }

    fn execute_affected(
        &mut self,
        sql: &str,
        params: Vec<gluesql::core::prelude::ParamLiteral>,
    ) -> Result<u64> {
        let payloads = self.execute_params(sql, params)?;
        let mut affected = 0u64;
        for payload in payloads {
            match payload {
                gluesql::core::prelude::Payload::Insert(count)
                | gluesql::core::prelude::Payload::Update(count)
                | gluesql::core::prelude::Payload::Delete(count) => {
                    affected += count as u64;
                }
                _ => {}
            }
        }
        validate_affected(affected)
    }
}

fn glue_value_checksum(value: &gluesql::core::data::Value) -> u64 {
    use gluesql::core::data::Value as V;
    match value {
        V::Bool(v) => u64::from(*v),
        V::I8(v) => *v as u64,
        V::I16(v) => *v as u64,
        V::I32(v) => *v as u64,
        V::I64(v) => *v as u64,
        V::I128(v) => *v as u64,
        V::U8(v) => u64::from(*v),
        V::U16(v) => u64::from(*v),
        V::U32(v) => u64::from(*v),
        V::U64(v) => *v,
        V::U128(v) => *v as u64,
        V::F32(v) => *v as u64,
        V::F64(v) => *v as u64,
        V::Decimal(v) => v.mantissa() as u64,
        V::Str(v) => v.len() as u64,
        V::Bytea(v) => v.len() as u64,
        V::Null => 0,
        other => format!("{other:?}").len() as u64,
    }
}

macro_rules! glue_params {
    ($($value:expr),+ $(,)?) => {
        vec![$(gluesql::core::translate::IntoParamLiteral::into_param_literal($value)),+]
    };
}

impl<S> BenchEngine for GlueEngine<S>
where
    S: gluesql::core::store::GStore
        + gluesql::core::store::GStoreMut
        + gluesql::core::store::Planner,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn notes(&self) -> &'static str {
        if self.memory {
            "GlueSQL memory storage; transaction control treated as a no-op because MemoryStorage lacks transactions"
        } else {
            "GlueSQL redb storage; SQL text re-planned for each execute_with_params call"
        }
    }

    fn setup(&mut self) -> Result<()> {
        for sql in setup_sql() {
            if self.memory && sql.starts_with("CREATE INDEX") {
                // GlueSQL's MemoryStorage intentionally does not implement the
                // Index/IndexMut storage traits. Keep the data workload identical
                // and let the branch-scan measurement expose that missing access path.
                continue;
            }
            self.execute_params(sql, Vec::new())?;
        }
        Ok(())
    }

    fn begin(&mut self) -> Result<()> {
        if !self.memory {
            self.execute_params("START TRANSACTION", Vec::new())?;
        }
        Ok(())
    }

    fn commit(&mut self) -> Result<()> {
        if !self.memory {
            self.execute_params("COMMIT", Vec::new())?;
        }
        Ok(())
    }

    fn insert_account(&mut self, row: &AccountRow) -> Result<u64> {
        self.execute_affected(
            "INSERT INTO bench_accounts(id, branch, balance_cents, name) VALUES ($1, $2, $3, $4)",
            glue_params![row.id, row.branch, row.balance_cents, row.name.clone()],
        )
    }

    fn insert_audit(&mut self, id: i64, account_id: i64, amount_cents: i64) -> Result<u64> {
        self.execute_affected(
            "INSERT INTO bench_audit(id, account_id, amount_cents) VALUES ($1, $2, $3)",
            glue_params![id, account_id, amount_cents],
        )
    }

    fn update_balance(&mut self, id: i64, delta_cents: i64) -> Result<u64> {
        self.execute_affected(
            "UPDATE bench_accounts SET balance_cents = balance_cents + $1 WHERE id = $2",
            glue_params![delta_cents, id],
        )
    }

    fn point_select(&mut self, id: i64) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id = $1",
            glue_params![id],
        )
    }

    fn range_scan(&mut self, start_id: i64, end_id: i64) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id >= $1 AND id < $2 ORDER BY id",
            glue_params![start_id, end_id],
        )
    }

    fn branch_scan(&mut self, branch: i64) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE branch = $1",
            glue_params![branch],
        )
    }

    fn aggregate_accounts(&mut self) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT branch, COUNT(*), SUM(balance_cents) FROM bench_accounts GROUP BY branch ORDER BY branch",
            Vec::new(),
        )
    }

    fn join_audit_count(&mut self, branch: i64) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = $1",
            glue_params![branch],
        )
    }
}

// ---------- DuckDB ----------

struct DuckdbEngine {
    conn: duckdb::Connection,
    memory: bool,
}

impl DuckdbEngine {
    fn new(memory: bool, path: Option<&Path>) -> Result<Self> {
        let conn = if memory {
            duckdb::Connection::open_in_memory()
        } else {
            duckdb::Connection::open(path.expect("duckdb path"))
        }
        .context("open duckdb benchmark database")?;
        conn.execute_batch("PRAGMA threads=1")
            .context("configure duckdb single-threaded execution")?;
        Ok(Self { conn, memory })
    }

    fn query_outcome(&mut self, sql: &str, params: impl duckdb::Params) -> Result<QueryOutcome> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows = stmt.query(params)?;
        let mut outcome = QueryOutcome::default();
        while let Some(row) = rows.next()? {
            outcome.rows += 1;
            let width = row.as_ref().column_count();
            let mut parts = Vec::with_capacity(width);
            for index in 0..width {
                let value: duckdb::types::Value = row.get(index)?;
                parts.push(duckdb_value_checksum(&value));
            }
            outcome.checksum = combine_checksum(outcome.checksum, row_checksum(&parts));
        }
        Ok(outcome)
    }
}

fn duckdb_value_checksum(value: &duckdb::types::Value) -> u64 {
    use duckdb::types::Value as V;
    match value {
        V::Null => 0,
        V::Boolean(v) => u64::from(*v),
        V::TinyInt(v) => *v as u64,
        V::SmallInt(v) => *v as u64,
        V::Int(v) => *v as u64,
        V::BigInt(v) => *v as u64,
        V::HugeInt(v) => *v as u64,
        V::UHugeInt(v) => *v as u64,
        V::UTinyInt(v) => u64::from(*v),
        V::USmallInt(v) => u64::from(*v),
        V::UInt(v) => u64::from(*v),
        V::UBigInt(v) => *v,
        V::Float(v) => *v as u64,
        V::Double(v) => *v as u64,
        V::Text(v) => v.len() as u64,
        V::Blob(v) | V::Geometry(v) => v.len() as u64,
        other => format!("{other:?}").len() as u64,
    }
}

impl BenchEngine for DuckdbEngine {
    fn name(&self) -> &'static str {
        if self.memory {
            "duckdb-memory"
        } else {
            "duckdb-file"
        }
    }

    fn notes(&self) -> &'static str {
        "DuckDB embedded; cached prepared statements; PRAGMA threads=1 for single-threaded comparison"
    }

    fn setup(&mut self) -> Result<()> {
        for sql in setup_sql() {
            self.conn.execute_batch(sql)?;
        }
        Ok(())
    }

    fn begin(&mut self) -> Result<()> {
        self.conn.execute_batch("BEGIN TRANSACTION")?;
        Ok(())
    }

    fn commit(&mut self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        Ok(())
    }

    fn checkpoint(&mut self) -> Result<()> {
        if !self.memory {
            self.conn.execute_batch("CHECKPOINT")?;
        }
        Ok(())
    }

    fn insert_account(&mut self, row: &AccountRow) -> Result<u64> {
        let affected = self
            .conn
            .prepare_cached(
                "INSERT INTO bench_accounts(id, branch, balance_cents, name) VALUES ($1, $2, $3, $4)",
            )?
            .execute(duckdb::params![
                row.id,
                row.branch,
                row.balance_cents,
                row.name
            ])? as u64;
        validate_affected(affected)
    }

    fn insert_audit(&mut self, id: i64, account_id: i64, amount_cents: i64) -> Result<u64> {
        let affected = self
            .conn
            .prepare_cached(
                "INSERT INTO bench_audit(id, account_id, amount_cents) VALUES ($1, $2, $3)",
            )?
            .execute(duckdb::params![id, account_id, amount_cents])? as u64;
        validate_affected(affected)
    }

    fn update_balance(&mut self, id: i64, delta_cents: i64) -> Result<u64> {
        let affected = self
            .conn
            .prepare_cached(
                "UPDATE bench_accounts SET balance_cents = balance_cents + $1 WHERE id = $2",
            )?
            .execute(duckdb::params![delta_cents, id])? as u64;
        validate_affected(affected)
    }

    fn point_select(&mut self, id: i64) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id = $1",
            duckdb::params![id],
        )
    }

    fn range_scan(&mut self, start_id: i64, end_id: i64) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id >= $1 AND id < $2 ORDER BY id",
            duckdb::params![start_id, end_id],
        )
    }

    fn branch_scan(&mut self, branch: i64) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE branch = $1",
            duckdb::params![branch],
        )
    }

    fn aggregate_accounts(&mut self) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT branch, COUNT(*), SUM(balance_cents) FROM bench_accounts GROUP BY branch ORDER BY branch",
            [],
        )
    }

    fn join_audit_count(&mut self, branch: i64) -> Result<QueryOutcome> {
        self.query_outcome(
            "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = $1",
            duckdb::params![branch],
        )
    }
}

// ---------- construction ----------

pub fn available_engines() -> &'static [&'static str] {
    &[
        "trixdb-file",
        "trixdb-file-volatile",
        "trixdb-memory",
        "sqlite-file",
        "sqlite-memory",
        "gluesql-redb",
        "gluesql-memory",
        "duckdb-file",
        "duckdb-memory",
    ]
}

pub fn create_engine(kind: &str, root: &Path) -> Result<Box<dyn BenchEngine>> {
    std::fs::create_dir_all(root)?;
    match kind {
        "trixdb-file" => {
            let path = root.join("trixdb");
            std::fs::create_dir_all(&path)?;
            Ok(Box::new(TrixdbEngine::new(
                false,
                Some(&path),
                trixdb::storage::RedbDurability::Immediate,
                "trixdb-file",
            )?))
        }
        "trixdb-file-volatile" => {
            let path = root.join("trixdb-volatile");
            std::fs::create_dir_all(&path)?;
            Ok(Box::new(TrixdbEngine::new(
                false,
                Some(&path),
                trixdb::storage::RedbDurability::None,
                "trixdb-file-volatile",
            )?))
        }
        "trixdb-memory" => Ok(Box::new(TrixdbEngine::new(
            true,
            None,
            trixdb::storage::RedbDurability::Immediate,
            "trixdb-memory",
        )?)),
        "sqlite-file" => Ok(Box::new(SqliteEngine::new(
            false,
            Some(&root.join("sqlite.db")),
        )?)),
        "sqlite-memory" => Ok(Box::new(SqliteEngine::new(true, None)?)),
        "gluesql-redb" => {
            let storage = gluesql::gluesql_redb_storage::RedbStorage::new(root.join("glue.redb"))
                .map_err(|error| anyhow!(error.to_string()))?;
            Ok(Box::new(GlueEngine::new(storage, false, "gluesql-redb")))
        }
        "gluesql-memory" => {
            let storage = gluesql::gluesql_memory_storage::MemoryStorage::default();
            Ok(Box::new(GlueEngine::new(storage, true, "gluesql-memory")))
        }
        "duckdb-file" => Ok(Box::new(DuckdbEngine::new(
            false,
            Some(&root.join("duckdb.db")),
        )?)),
        "duckdb-memory" => Ok(Box::new(DuckdbEngine::new(true, None)?)),
        other => Err(anyhow!(
            "unknown engine `{other}`; available: {}",
            available_engines().join(",")
        )),
    }
}

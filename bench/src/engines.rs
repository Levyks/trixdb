use std::path::Path;

use anyhow::{Context, Result, anyhow};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountRow {
    pub id: i64,
    pub branch: i64,
    pub balance_cents: i64,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditRow {
    pub id: i64,
    pub account_id: i64,
    pub amount_cents: i64,
}

/// Canonical typed value used for full-value comparison across engines.
/// Every adapter converts its native representation into this model, so the
/// harness — not the engines — owns result consumption, checksums and
/// verification with literally identical sink semantics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BenchValue {
    Null,
    Int(i64),
    Text(String),
}

impl BenchValue {
    pub fn as_int(&self) -> Result<i64> {
        match self {
            BenchValue::Int(v) => Ok(*v),
            other => Err(anyhow!("expected integer value, got {other:?}")),
        }
    }
}

/// One result row in canonical form.
pub type BenchRow = Vec<BenchValue>;

pub trait BenchEngine {
    fn name(&self) -> &'static str;
    fn notes(&self) -> &'static str {
        ""
    }
    fn setup(&mut self) -> Result<()>;
    fn begin(&mut self) -> Result<()>;
    fn commit(&mut self) -> Result<()>;
    fn rollback(&mut self) -> Result<()>;
    fn checkpoint(&mut self) -> Result<()> {
        Ok(())
    }

    fn insert_account(&mut self, row: &AccountRow) -> Result<u64>;
    fn insert_audit(&mut self, id: i64, account_id: i64, amount_cents: i64) -> Result<u64>;
    fn update_balance(&mut self, id: i64, delta_cents: i64) -> Result<u64>;

    /// Read methods return fully typed rows. The timed loop consumes them
    /// through the harness sink; validation compares them value by value.
    fn point_select(&mut self, id: i64) -> Result<Vec<BenchRow>>;
    fn range_scan(&mut self, start_id: i64, end_id: i64) -> Result<Vec<BenchRow>>;
    fn branch_scan(&mut self, branch: i64) -> Result<Vec<BenchRow>>;
    /// `(branch, count, sum)` ordered by branch.
    fn aggregate_accounts(&mut self) -> Result<Vec<BenchRow>>;
    fn join_audit_count(&mut self, branch: i64) -> Result<Vec<BenchRow>>;

    /// Untimed full-table ordered exports used by the independent-model
    /// state verification. Accounts ordered by id, audit by id.
    fn export_accounts(&mut self) -> Result<Vec<AccountRow>>;
    fn export_audit(&mut self) -> Result<Vec<AuditRow>>;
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

const EXPORT_ACCOUNTS_SQL: &str =
    "SELECT id, branch, balance_cents, name FROM bench_accounts ORDER BY id";
const EXPORT_AUDIT_SQL: &str = "SELECT id, account_id, amount_cents FROM bench_audit ORDER BY id";

fn validate_affected(affected: u64) -> Result<u64> {
    if affected == 0 {
        Err(anyhow!("statement affected zero rows"))
    } else {
        Ok(affected)
    }
}

fn account_from_row(row: &BenchRow) -> Result<AccountRow> {
    if row.len() != 4 {
        return Err(anyhow!(
            "account row has {} columns instead of 4",
            row.len()
        ));
    }
    let name = match &row[3] {
        BenchValue::Text(name) => name.clone(),
        other => return Err(anyhow!("account name is not text: {other:?}")),
    };
    Ok(AccountRow {
        id: row[0].as_int()?,
        branch: row[1].as_int()?,
        balance_cents: row[2].as_int()?,
        name,
    })
}

fn audit_from_row(row: &BenchRow) -> Result<AuditRow> {
    if row.len() != 3 {
        return Err(anyhow!("audit row has {} columns instead of 3", row.len()));
    }
    Ok(AuditRow {
        id: row[0].as_int()?,
        account_id: row[1].as_int()?,
        amount_cents: row[2].as_int()?,
    })
}

pub fn accounts_from_rows(rows: &[BenchRow]) -> Result<Vec<AccountRow>> {
    rows.iter().map(account_from_row).collect()
}

pub fn audit_from_rows(rows: &[BenchRow]) -> Result<Vec<AuditRow>> {
    rows.iter().map(audit_from_row).collect()
}

// ---------- trixdb ----------

struct TrixdbEngine {
    session: trixdb::Session,
    name: &'static str,
}

impl TrixdbEngine {
    fn new(
        memory: bool,
        path: Option<&Path>,
        durability: trixdb_storage::RedbDurability,
        name: &'static str,
    ) -> Result<Self> {
        let options = trixdb::EngineOptions {
            retention_janitor_interval: None,
            unique_build_budget: 1_000_000,
            redb_durability: durability,
            ..Default::default()
        };
        let db = if memory {
            trixdb::Database::in_memory_with_options(options)
        } else {
            trixdb::Database::open_with_options(path.expect("persistent trixdb path"), options)
        }
        .map_err(|error| anyhow!(error.to_string()))?;
        let session = db.session().unwrap();
        Ok(Self { session, name })
    }

    fn execute(&mut self, sql: &str, binds: &[trixdb::Value]) -> Result<trixdb::Execution> {
        self.session
            .execute(sql, binds)
            .map_err(|error| anyhow!(error.to_string()))
    }

    fn query_rows(&mut self, sql: &str, binds: &[trixdb::Value]) -> Result<Vec<BenchRow>> {
        match self.execute(sql, binds)?.outcome {
            trixdb::Outcome::Rows(mut rows) => {
                let mut out = Vec::new();
                while let Some(row) = rows
                    .next_row()
                    .map_err(|error| anyhow!(error.to_string()))?
                {
                    out.push(
                        row.values
                            .iter()
                            .map(bench_value_from_trix)
                            .collect::<Result<Vec<_>>>()?,
                    );
                }
                Ok(out)
            }
            other => Err(anyhow!(
                "expected rows but statement completed as {other:?}"
            )),
        }
    }

    fn execute_affected(&mut self, sql: &str, binds: &[trixdb::Value]) -> Result<u64> {
        match self.execute(sql, binds)?.outcome {
            trixdb::Outcome::Mutation(mutation) => validate_affected(mutation.affected),
            trixdb::Outcome::Command => validate_affected(0),
            trixdb::Outcome::Rows(_) => Err(anyhow!("expected affected count, got rows")),
            trixdb::Outcome::Plsql(_) => Err(anyhow!("expected affected count, got plsql")),
            trixdb::Outcome::Call(_) => Err(anyhow!("expected affected count, got a call result")),
        }
    }
}

fn bench_value_from_trix(value: &trixdb::Value) -> Result<BenchValue> {
    Ok(match value {
        trixdb::Value::Null => BenchValue::Null,
        trixdb::Value::Bool(v) => BenchValue::Int(i64::from(*v)),
        trixdb::Value::Int64(v) => BenchValue::Int(*v),
        trixdb::Value::Decimal(v) => BenchValue::Int(
            v.to_i64()
                .ok_or_else(|| anyhow!("decimal {v} in benchmark row is not an i64"))?,
        ),
        trixdb::Value::Varchar(v) => BenchValue::Text(v.clone()),
        other => return Err(anyhow!("unsupported trixdb value in benchmark: {other:?}")),
    })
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

    fn rollback(&mut self) -> Result<()> {
        self.execute("ROLLBACK", &[])?;
        Ok(())
    }

    fn insert_account(&mut self, row: &AccountRow) -> Result<u64> {
        self.execute_affected(
            "INSERT INTO bench_accounts(id, branch, balance_cents, name) VALUES ($1, $2, $3, $4)",
            &[
                trixdb::Value::Int64(row.id),
                trixdb::Value::Int64(row.branch),
                trixdb::Value::Int64(row.balance_cents),
                trixdb::Value::Varchar(row.name.clone()),
            ],
        )
    }

    fn insert_audit(&mut self, id: i64, account_id: i64, amount_cents: i64) -> Result<u64> {
        self.execute_affected(
            "INSERT INTO bench_audit(id, account_id, amount_cents) VALUES ($1, $2, $3)",
            &[
                trixdb::Value::Int64(id),
                trixdb::Value::Int64(account_id),
                trixdb::Value::Int64(amount_cents),
            ],
        )
    }

    fn update_balance(&mut self, id: i64, delta_cents: i64) -> Result<u64> {
        self.execute_affected(
            "UPDATE bench_accounts SET balance_cents = balance_cents + $1 WHERE id = $2",
            &[trixdb::Value::Int64(delta_cents), trixdb::Value::Int64(id)],
        )
    }

    fn point_select(&mut self, id: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id = $1",
            &[trixdb::Value::Int64(id)],
        )
    }

    fn range_scan(&mut self, start_id: i64, end_id: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id >= $1 AND id < $2 ORDER BY id",
            &[trixdb::Value::Int64(start_id), trixdb::Value::Int64(end_id)],
        )
    }

    fn branch_scan(&mut self, branch: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE branch = $1",
            &[trixdb::Value::Int64(branch)],
        )
    }

    fn aggregate_accounts(&mut self) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT branch, COUNT(*), SUM(balance_cents) FROM bench_accounts GROUP BY branch ORDER BY branch",
            &[],
        )
    }

    fn join_audit_count(&mut self, branch: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = $1",
            &[trixdb::Value::Int64(branch)],
        )
    }

    fn export_accounts(&mut self) -> Result<Vec<AccountRow>> {
        accounts_from_rows(&self.query_rows(EXPORT_ACCOUNTS_SQL, &[])?)
    }

    fn export_audit(&mut self) -> Result<Vec<AuditRow>> {
        audit_from_rows(&self.query_rows(EXPORT_AUDIT_SQL, &[])?)
    }
}

// ---------- SQLite ----------

struct SqliteEngine {
    conn: rusqlite::Connection,
    memory: bool,
    name: &'static str,
    synchronous: String,
}

impl SqliteEngine {
    fn new(memory: bool, path: Option<&Path>) -> Result<Self> {
        Self::with_synchronous(memory, path, "NORMAL", "sqlite-file")
    }

    /// `synchronous` is part of the durability contract being measured:
    /// WAL+FULL fsyncs every commit, which is the honest comparison for
    /// trixdb's default Immediate durability — WAL+NORMAL is strictly
    /// weaker and is never the comparison of record for durable writes.
    fn with_synchronous(
        memory: bool,
        path: Option<&Path>,
        synchronous: &str,
        name: &'static str,
    ) -> Result<Self> {
        let conn = if memory {
            rusqlite::Connection::open_in_memory()
        } else {
            rusqlite::Connection::open(path.expect("sqlite path"))
        }
        .context("open sqlite benchmark database")?;
        if !memory {
            conn.execute_batch(&format!(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = {synchronous};
                 PRAGMA temp_store = MEMORY;
                 PRAGMA cache_size = -65536;"
            ))
            .context("configure sqlite")?;
        } else {
            conn.execute_batch("PRAGMA temp_store = MEMORY; PRAGMA cache_size = -65536;")
                .context("configure sqlite memory database")?;
        }
        Ok(Self {
            conn,
            memory,
            name,
            synchronous: synchronous.to_string(),
        })
    }

    fn query_rows(&mut self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<BenchRow>> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows = stmt.query(params)?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let width = row.as_ref().column_count();
            let mut bench_row = Vec::with_capacity(width);
            for index in 0..width {
                let value: rusqlite::types::Value = row.get(index)?;
                bench_row.push(bench_value_from_sqlite(&value)?);
            }
            out.push(bench_row);
        }
        Ok(out)
    }
}

fn bench_value_from_sqlite(value: &rusqlite::types::Value) -> Result<BenchValue> {
    Ok(match value {
        rusqlite::types::Value::Null => BenchValue::Null,
        rusqlite::types::Value::Integer(v) => BenchValue::Int(*v),
        rusqlite::types::Value::Text(v) => BenchValue::Text(v.clone()),
        other => return Err(anyhow!("unsupported sqlite value in benchmark: {other:?}")),
    })
}

impl BenchEngine for SqliteEngine {
    fn name(&self) -> &'static str {
        self.name
    }

    fn notes(&self) -> &'static str {
        if self.memory {
            "in-memory SQLite; cached prepared statements"
        } else if self.synchronous == "FULL" {
            "file SQLite; WAL; synchronous=FULL; cached prepared statements"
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

    fn rollback(&mut self) -> Result<()> {
        self.conn.execute_batch("ROLLBACK")?;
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

    fn point_select(&mut self, id: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id = $1",
            rusqlite::params![id],
        )
    }

    fn range_scan(&mut self, start_id: i64, end_id: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id >= $1 AND id < $2 ORDER BY id",
            rusqlite::params![start_id, end_id],
        )
    }

    fn branch_scan(&mut self, branch: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE branch = $1",
            rusqlite::params![branch],
        )
    }

    fn aggregate_accounts(&mut self) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT branch, COUNT(*), SUM(balance_cents) FROM bench_accounts GROUP BY branch ORDER BY branch",
            [],
        )
    }

    fn join_audit_count(&mut self, branch: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = $1",
            rusqlite::params![branch],
        )
    }

    fn export_accounts(&mut self) -> Result<Vec<AccountRow>> {
        accounts_from_rows(&self.query_rows(EXPORT_ACCOUNTS_SQL, [])?)
    }

    fn export_audit(&mut self) -> Result<Vec<AuditRow>> {
        audit_from_rows(&self.query_rows(EXPORT_AUDIT_SQL, [])?)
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

    fn query_rows(
        &mut self,
        sql: &str,
        params: Vec<gluesql::core::prelude::ParamLiteral>,
    ) -> Result<Vec<BenchRow>> {
        let payloads = self.execute_params(sql, params)?;
        let mut out = Vec::new();
        for payload in payloads {
            if let gluesql::core::prelude::Payload::Select { rows, .. } = payload {
                for row in rows {
                    out.push(
                        row.iter()
                            .map(bench_value_from_glue)
                            .collect::<Result<Vec<_>>>()?,
                    );
                }
            }
        }
        Ok(out)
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

fn bench_value_from_glue(value: &gluesql::core::data::Value) -> Result<BenchValue> {
    use gluesql::core::data::Value as V;
    Ok(match value {
        V::Bool(v) => BenchValue::Int(i64::from(*v)),
        V::I8(v) => BenchValue::Int(i64::from(*v)),
        V::I16(v) => BenchValue::Int(i64::from(*v)),
        V::I32(v) => BenchValue::Int(i64::from(*v)),
        V::I64(v) => BenchValue::Int(*v),
        V::U8(v) => BenchValue::Int(i64::from(*v)),
        V::U16(v) => BenchValue::Int(i64::from(*v)),
        V::U32(v) => BenchValue::Int(i64::from(*v)),
        V::U64(v) => BenchValue::Int(
            (*v).try_into()
                .map_err(|_| anyhow!("u64 value {v} does not fit i64"))?,
        ),
        V::I128(v) => BenchValue::Int(
            (*v).try_into()
                .map_err(|_| anyhow!("i128 value {v} does not fit i64"))?,
        ),
        V::U128(v) => BenchValue::Int(
            (*v).try_into()
                .map_err(|_| anyhow!("u128 value {v} does not fit i64"))?,
        ),
        V::Str(v) => BenchValue::Text(v.clone()),
        V::Null => BenchValue::Null,
        other => return Err(anyhow!("unsupported gluesql value in benchmark: {other:?}")),
    })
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

    fn rollback(&mut self) -> Result<()> {
        if !self.memory {
            self.execute_params("ROLLBACK", Vec::new())?;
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

    fn point_select(&mut self, id: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id = $1",
            glue_params![id],
        )
    }

    fn range_scan(&mut self, start_id: i64, end_id: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id >= $1 AND id < $2 ORDER BY id",
            glue_params![start_id, end_id],
        )
    }

    fn branch_scan(&mut self, branch: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE branch = $1",
            glue_params![branch],
        )
    }

    fn aggregate_accounts(&mut self) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT branch, COUNT(*), SUM(balance_cents) FROM bench_accounts GROUP BY branch ORDER BY branch",
            Vec::new(),
        )
    }

    fn join_audit_count(&mut self, branch: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = $1",
            glue_params![branch],
        )
    }

    fn export_accounts(&mut self) -> Result<Vec<AccountRow>> {
        accounts_from_rows(&self.query_rows(EXPORT_ACCOUNTS_SQL, Vec::new())?)
    }

    fn export_audit(&mut self) -> Result<Vec<AuditRow>> {
        audit_from_rows(&self.query_rows(EXPORT_AUDIT_SQL, Vec::new())?)
    }
}

// ---------- DuckDB ----------

#[cfg(feature = "duckdb")]
struct DuckdbEngine {
    conn: duckdb::Connection,
    memory: bool,
}

#[cfg(feature = "duckdb")]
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

    fn query_rows(&mut self, sql: &str, params: impl duckdb::Params) -> Result<Vec<BenchRow>> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows = stmt.query(params)?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let width = row.as_ref().column_count();
            let mut bench_row = Vec::with_capacity(width);
            for index in 0..width {
                let value: duckdb::types::Value = row.get(index)?;
                bench_row.push(bench_value_from_duckdb(&value)?);
            }
            out.push(bench_row);
        }
        Ok(out)
    }
}

#[cfg(feature = "duckdb")]
fn bench_value_from_duckdb(value: &duckdb::types::Value) -> Result<BenchValue> {
    use duckdb::types::Value as V;
    Ok(match value {
        V::Null => BenchValue::Null,
        V::Boolean(v) => BenchValue::Int(i64::from(*v)),
        V::TinyInt(v) => BenchValue::Int(i64::from(*v)),
        V::SmallInt(v) => BenchValue::Int(i64::from(*v)),
        V::Int(v) => BenchValue::Int(i64::from(*v)),
        V::BigInt(v) => BenchValue::Int(*v),
        // DuckDB returns COUNT(*) as HugeInt; benchmark counts fit i64.
        V::HugeInt(v) => BenchValue::Int(
            (*v).try_into()
                .map_err(|_| anyhow!("hugeint value {v} does not fit i64"))?,
        ),
        V::UHugeInt(v) => BenchValue::Int(
            (*v).try_into()
                .map_err(|_| anyhow!("uhugeint value {v} does not fit i64"))?,
        ),
        V::Text(v) => BenchValue::Text(v.clone()),
        other => return Err(anyhow!("unsupported duckdb value in benchmark: {other:?}")),
    })
}

#[cfg(feature = "duckdb")]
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

    fn rollback(&mut self) -> Result<()> {
        self.conn.execute_batch("ROLLBACK")?;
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

    fn point_select(&mut self, id: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id = $1",
            duckdb::params![id],
        )
    }

    fn range_scan(&mut self, start_id: i64, end_id: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id >= $1 AND id < $2 ORDER BY id",
            duckdb::params![start_id, end_id],
        )
    }

    fn branch_scan(&mut self, branch: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE branch = $1",
            duckdb::params![branch],
        )
    }

    fn aggregate_accounts(&mut self) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT branch, COUNT(*), SUM(balance_cents) FROM bench_accounts GROUP BY branch ORDER BY branch",
            [],
        )
    }

    fn join_audit_count(&mut self, branch: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = $1",
            duckdb::params![branch],
        )
    }

    fn export_accounts(&mut self) -> Result<Vec<AccountRow>> {
        accounts_from_rows(&self.query_rows(EXPORT_ACCOUNTS_SQL, [])?)
    }

    fn export_audit(&mut self) -> Result<Vec<AuditRow>> {
        audit_from_rows(&self.query_rows(EXPORT_AUDIT_SQL, [])?)
    }
}

// ---------- Turso ----------

/// Turso (pure-Rust SQLite rewrite) is async-native; the harness trait is
/// synchronous, so the adapter owns a dedicated current-thread runtime and
/// blocks on each operation. Prepared statements go through turso's
/// `prepare_cached` for parity with the rusqlite adapter.
struct TursoEngine {
    rt: tokio::runtime::Runtime,
    conn: turso::Connection,
    memory: bool,
}

impl TursoEngine {
    fn new(memory: bool, path: Option<&Path>) -> Result<Self> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("build turso runtime")?;
        let db = rt
            .block_on(async {
                if memory {
                    turso::Builder::new_local(":memory:").build().await
                } else {
                    let raw = path.expect("turso path").to_string_lossy().into_owned();
                    turso::Builder::new_local(&raw).build().await
                }
            })
            .map_err(|error| anyhow!("open turso benchmark database: {error}"))?;
        let conn = db
            .connect()
            .map_err(|error| anyhow!("connect turso benchmark database: {error}"))?;
        Ok(Self { rt, conn, memory })
    }

    fn query_rows(
        &mut self,
        sql: &str,
        params: impl turso::IntoParams + Send,
    ) -> Result<Vec<BenchRow>> {
        self.rt.block_on(async {
            let mut rows = self
                .conn
                .query(sql, params)
                .await
                .map_err(|error| anyhow!("turso query: {error}"))?;
            let mut out = Vec::new();
            while let Some(row) = rows
                .next()
                .await
                .map_err(|error| anyhow!("turso row iteration: {error}"))?
            {
                let width = row.column_count();
                let mut bench_row = Vec::with_capacity(width);
                for index in 0..width {
                    let value = row
                        .get_value(index)
                        .map_err(|error| anyhow!("turso value decode: {error}"))?;
                    bench_row.push(bench_value_from_turso(&value)?);
                }
                out.push(bench_row);
            }
            Ok(out)
        })
    }

    fn execute_cached(&mut self, sql: &str, params: impl turso::IntoParams + Send) -> Result<u64> {
        self.rt.block_on(async {
            let mut stmt = self
                .conn
                .prepare_cached(sql)
                .await
                .map_err(|error| anyhow!("turso prepare: {error}"))?;
            let affected = stmt
                .execute(params)
                .await
                .map_err(|error| anyhow!("turso execute: {error}"))?;
            validate_affected(affected)
        })
    }
}

fn bench_value_from_turso(value: &turso::Value) -> Result<BenchValue> {
    Ok(match value {
        turso::Value::Null => BenchValue::Null,
        turso::Value::Integer(v) => BenchValue::Int(*v),
        turso::Value::Text(v) => BenchValue::Text(v.clone()),
        other => return Err(anyhow!("unsupported turso value in benchmark: {other:?}")),
    })
}

impl BenchEngine for TursoEngine {
    fn name(&self) -> &'static str {
        if self.memory {
            "turso-memory"
        } else {
            "turso-file"
        }
    }

    fn notes(&self) -> &'static str {
        if self.memory {
            "in-memory turso; cached prepared statements"
        } else {
            "file turso; engine defaults (native MVCC); cached prepared statements"
        }
    }

    fn setup(&mut self) -> Result<()> {
        self.rt.block_on(async {
            for sql in setup_sql() {
                self.conn
                    .execute_batch(sql)
                    .await
                    .map_err(|error| anyhow!("turso setup: {error}"))?;
            }
            Ok(())
        })
    }

    fn begin(&mut self) -> Result<()> {
        self.rt.block_on(async {
            self.conn
                .execute_batch("BEGIN")
                .await
                .map_err(|error| anyhow!("turso begin: {error}"))?;
            Ok(())
        })
    }

    fn commit(&mut self) -> Result<()> {
        self.rt.block_on(async {
            self.conn
                .execute_batch("COMMIT")
                .await
                .map_err(|error| anyhow!("turso commit: {error}"))?;
            Ok(())
        })
    }

    fn rollback(&mut self) -> Result<()> {
        self.rt.block_on(async {
            self.conn
                .execute_batch("ROLLBACK")
                .await
                .map_err(|error| anyhow!("turso rollback: {error}"))?;
            Ok(())
        })
    }

    fn insert_account(&mut self, row: &AccountRow) -> Result<u64> {
        self.execute_cached(
            "INSERT INTO bench_accounts(id, branch, balance_cents, name) VALUES ($1, $2, $3, $4)",
            (row.id, row.branch, row.balance_cents, row.name.clone()),
        )
    }

    fn insert_audit(&mut self, id: i64, account_id: i64, amount_cents: i64) -> Result<u64> {
        self.execute_cached(
            "INSERT INTO bench_audit(id, account_id, amount_cents) VALUES ($1, $2, $3)",
            (id, account_id, amount_cents),
        )
    }

    fn update_balance(&mut self, id: i64, delta_cents: i64) -> Result<u64> {
        self.execute_cached(
            "UPDATE bench_accounts SET balance_cents = balance_cents + $1 WHERE id = $2",
            (delta_cents, id),
        )
    }

    fn point_select(&mut self, id: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id = $1",
            [id],
        )
    }

    fn range_scan(&mut self, start_id: i64, end_id: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id >= $1 AND id < $2 ORDER BY id",
            [start_id, end_id],
        )
    }

    fn branch_scan(&mut self, branch: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE branch = $1",
            [branch],
        )
    }

    fn aggregate_accounts(&mut self) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT branch, COUNT(*), SUM(balance_cents) FROM bench_accounts GROUP BY branch ORDER BY branch",
            (),
        )
    }

    fn join_audit_count(&mut self, branch: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = $1",
            [branch],
        )
    }

    fn export_accounts(&mut self) -> Result<Vec<AccountRow>> {
        accounts_from_rows(&self.query_rows(EXPORT_ACCOUNTS_SQL, ())?)
    }

    fn export_audit(&mut self) -> Result<Vec<AuditRow>> {
        audit_from_rows(&self.query_rows(EXPORT_AUDIT_SQL, ())?)
    }
}

// ---------- Stoolap ----------

struct StoolapEngine {
    db: stoolap::Database,
    tx: Option<stoolap::api::Transaction>,
    stmts: std::collections::HashMap<&'static str, stoolap::Statement>,
    memory: bool,
    name: &'static str,
}

impl StoolapEngine {
    fn new(memory: bool, path: Option<&Path>) -> Result<Self> {
        let db = if memory {
            stoolap::Database::open_in_memory()
                .map_err(|error| anyhow!("stoolap open_in_memory: {error}"))?
        } else {
            let p = path.expect("persistent stoolap path");
            let dsn = format!("file://{}", p.to_string_lossy().replace('\\', "/"));
            stoolap::Database::open(&dsn)
                .map_err(|error| anyhow!("stoolap open `{dsn}`: {error}"))?
        };
        Ok(Self {
            db,
            tx: None,
            stmts: std::collections::HashMap::new(),
            memory,
            name: if memory {
                "stoolap-memory"
            } else {
                "stoolap-file"
            },
        })
    }

    fn prepare_cached(&mut self, sql: &'static str) -> Result<()> {
        if !self.stmts.contains_key(sql) {
            let stmt = self
                .db
                .prepare(sql)
                .map_err(|error| anyhow!("stoolap prepare `{sql}`: {error}"))?;
            self.stmts.insert(sql, stmt);
        }
        Ok(())
    }

    fn execute_cached<P: stoolap::Params>(&mut self, sql: &'static str, params: P) -> Result<u64> {
        self.prepare_cached(sql)?;
        let stmt = &self.stmts[sql];
        let affected = if let Some(tx) = &mut self.tx {
            stmt.execute_in(tx, params)
        } else {
            stmt.execute(params)
        }
        .map_err(|error| anyhow!("stoolap execute `{sql}`: {error}"))?;
        validate_affected(affected.max(0) as u64)
    }

    fn query_rows<P: stoolap::Params>(
        &mut self,
        sql: &'static str,
        params: P,
    ) -> Result<Vec<BenchRow>> {
        self.prepare_cached(sql)?;
        let stmt = &self.stmts[sql];
        let rows = if let Some(tx) = &mut self.tx {
            stmt.query_in(tx, params)
        } else {
            stmt.query(params)
        }
        .map_err(|error| anyhow!("stoolap query `{sql}`: {error}"))?;
        let mut out = Vec::new();
        for row in rows {
            let row = row.map_err(|error| anyhow!("stoolap row `{sql}`: {error}"))?;
            let len = row.len();
            let mut vals = Vec::with_capacity(len);
            for i in 0..len {
                let val = row
                    .get_value(i)
                    .ok_or_else(|| anyhow!("stoolap missing column {i}"))?;
                vals.push(bench_value_from_stoolap(val)?);
            }
            out.push(vals);
        }
        Ok(out)
    }
}

fn bench_value_from_stoolap(value: &stoolap::Value) -> Result<BenchValue> {
    Ok(match value {
        stoolap::Value::Null(_) => BenchValue::Null,
        stoolap::Value::Integer(v) => BenchValue::Int(*v),
        stoolap::Value::Boolean(v) => BenchValue::Int(i64::from(*v)),
        stoolap::Value::Float(v) if v.fract() == 0.0 => BenchValue::Int(*v as i64),
        stoolap::Value::Text(s) => BenchValue::Text(s.to_string()),
        other => return Err(anyhow!("unsupported stoolap value in benchmark: {other:?}")),
    })
}

impl BenchEngine for StoolapEngine {
    fn name(&self) -> &'static str {
        self.name
    }

    fn notes(&self) -> &'static str {
        if self.memory {
            "in-memory stoolap; MVCC; cached prepared statements"
        } else {
            "file stoolap; MVCC; cached prepared statements"
        }
    }

    fn setup(&mut self) -> Result<()> {
        for sql in setup_sql() {
            self.db
                .execute(sql, ())
                .map_err(|error| anyhow!("stoolap setup `{sql}`: {error}"))?;
        }
        Ok(())
    }

    fn begin(&mut self) -> Result<()> {
        self.tx = Some(
            self.db
                .begin()
                .map_err(|error| anyhow!("stoolap begin: {error}"))?,
        );
        Ok(())
    }

    fn commit(&mut self) -> Result<()> {
        if let Some(mut tx) = self.tx.take() {
            tx.commit()
                .map_err(|error| anyhow!("stoolap commit: {error}"))?;
        }
        Ok(())
    }

    fn rollback(&mut self) -> Result<()> {
        if let Some(mut tx) = self.tx.take() {
            tx.rollback()
                .map_err(|error| anyhow!("stoolap rollback: {error}"))?;
        }
        Ok(())
    }

    fn insert_account(&mut self, row: &AccountRow) -> Result<u64> {
        self.execute_cached(
            "INSERT INTO bench_accounts(id, branch, balance_cents, name) VALUES ($1, $2, $3, $4)",
            (row.id, row.branch, row.balance_cents, row.name.as_str()),
        )
    }

    fn insert_audit(&mut self, id: i64, account_id: i64, amount_cents: i64) -> Result<u64> {
        self.execute_cached(
            "INSERT INTO bench_audit(id, account_id, amount_cents) VALUES ($1, $2, $3)",
            (id, account_id, amount_cents),
        )
    }

    fn update_balance(&mut self, id: i64, delta_cents: i64) -> Result<u64> {
        self.execute_cached(
            "UPDATE bench_accounts SET balance_cents = balance_cents + $1 WHERE id = $2",
            (delta_cents, id),
        )
    }

    fn point_select(&mut self, id: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id = $1",
            (id,),
        )
    }

    fn range_scan(&mut self, start_id: i64, end_id: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id >= $1 AND id < $2 ORDER BY id",
            (start_id, end_id),
        )
    }

    fn branch_scan(&mut self, branch: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE branch = $1",
            (branch,),
        )
    }

    fn aggregate_accounts(&mut self) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT branch, COUNT(*), SUM(balance_cents) FROM bench_accounts GROUP BY branch ORDER BY branch",
            (),
        )
    }

    fn join_audit_count(&mut self, branch: i64) -> Result<Vec<BenchRow>> {
        self.query_rows(
            "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = $1",
            (branch,),
        )
    }

    fn export_accounts(&mut self) -> Result<Vec<AccountRow>> {
        accounts_from_rows(&self.query_rows(EXPORT_ACCOUNTS_SQL, ())?)
    }

    fn export_audit(&mut self) -> Result<Vec<AuditRow>> {
        audit_from_rows(&self.query_rows(EXPORT_AUDIT_SQL, ())?)
    }
}

// ---------- construction ----------

pub fn available_engines() -> &'static [&'static str] {
    &[
        "trixdb-file",
        "trixdb-file-volatile",
        "trixdb-memory",
        "sqlite-file",
        "sqlite-file-full",
        "sqlite-memory",
        "gluesql-redb",
        "gluesql-memory",
        "duckdb-file",
        "duckdb-memory",
        "turso-file",
        "turso-memory",
        "stoolap-file",
        "stoolap-memory",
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
                trixdb_storage::RedbDurability::Immediate,
                "trixdb-file",
            )?))
        }
        "trixdb-file-volatile" => {
            let path = root.join("trixdb-volatile");
            std::fs::create_dir_all(&path)?;
            Ok(Box::new(TrixdbEngine::new(
                false,
                Some(&path),
                trixdb_storage::RedbDurability::None,
                "trixdb-file-volatile",
            )?))
        }
        "trixdb-memory" => Ok(Box::new(TrixdbEngine::new(
            true,
            None,
            trixdb_storage::RedbDurability::Immediate,
            "trixdb-memory",
        )?)),
        "sqlite-file" => Ok(Box::new(SqliteEngine::new(
            false,
            Some(&root.join("sqlite.db")),
        )?)),
        "sqlite-memory" => Ok(Box::new(SqliteEngine::new(true, None)?)),
        "sqlite-file-full" => Ok(Box::new(SqliteEngine::with_synchronous(
            false,
            Some(&root.join("sqlite-full.db")),
            "FULL",
            "sqlite-file-full",
        )?)),
        "gluesql-redb" => {
            let storage = gluesql::gluesql_redb_storage::RedbStorage::new(root.join("glue.redb"))
                .map_err(|error| anyhow!(error.to_string()))?;
            Ok(Box::new(GlueEngine::new(storage, false, "gluesql-redb")))
        }
        "gluesql-memory" => {
            let storage = gluesql::gluesql_memory_storage::MemoryStorage::default();
            Ok(Box::new(GlueEngine::new(storage, true, "gluesql-memory")))
        }
        #[cfg(feature = "duckdb")]
        "duckdb-file" => Ok(Box::new(DuckdbEngine::new(
            false,
            Some(&root.join("duckdb.db")),
        )?)),
        #[cfg(feature = "duckdb")]
        "duckdb-memory" => Ok(Box::new(DuckdbEngine::new(true, None)?)),
        "turso-file" => Ok(Box::new(TursoEngine::new(
            false,
            Some(&root.join("turso.db")),
        )?)),
        "turso-memory" => Ok(Box::new(TursoEngine::new(true, None)?)),
        "stoolap-file" => Ok(Box::new(StoolapEngine::new(
            false,
            Some(&root.join("stoolap")),
        )?)),
        "stoolap-memory" => Ok(Box::new(StoolapEngine::new(true, None)?)),
        other => Err(anyhow!(
            "unknown engine `{other}`; available: {}",
            available_engines().join(",")
        )),
    }
}

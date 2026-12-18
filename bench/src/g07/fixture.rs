//! Engines, sessions, dataset loading and the loopback wire fixture.
//!
//! Every setting a sample reports (isolation, autocommit, durability) is set
//! here explicitly and, where the engine exposes a getter, read back and
//! asserted before anything is timed.

use std::path::Path;

use anyhow::{Result, anyhow, bail, ensure};
use tempfile::TempDir;
use trixdb_core::{Row, Value};
use trixdb_sql::{
    Engine, EngineExt as _, EngineOptions, IsolationLevel, Outcome, Session, SessionConfig,
};
use trixdb_storage::RedbDurability;

use crate::data::*;

pub fn engine_options() -> EngineOptions {
    EngineOptions {
        // No background janitor thread: it would allocate and run inside timed regions.
        retention_janitor_interval: None,
        redb_durability: RedbDurability::Immediate,
        ..EngineOptions::default()
    }
}

/// A fresh engine: file backed (redb, `Immediate` durability) or in memory.
pub fn open_engine(file: bool, dir: &Path, name: &str) -> Result<Engine> {
    Ok(if file {
        Engine::open_with_options(dir.join(name), engine_options())?
    } else {
        Engine::in_memory_with_options(engine_options())?
    })
}

pub fn durability_label(file: bool) -> String {
    if file {
        "redb:Immediate".into()
    } else {
        "memory:not_applicable".into()
    }
}

pub fn iso_label(i: IsolationLevel) -> &'static str {
    match i {
        IsolationLevel::ReadCommitted => "read_committed",
        IsolationLevel::Snapshot => "snapshot",
        IsolationLevel::RepeatableRead => "repeatable_read",
        IsolationLevel::ReadUncommitted => "read_uncommitted",
        IsolationLevel::Serializable => "serializable",
    }
}

/// Open a session with `isolation` and `autocommit` set and asserted.
pub fn open_session(
    engine: &Engine,
    isolation: IsolationLevel,
    autocommit: bool,
) -> Result<Session> {
    let mut session = engine.session(SessionConfig {
        autocommit,
        ..SessionConfig::oracle()
    });
    configure(&mut session, isolation, autocommit)?;
    Ok(session)
}

/// Set isolation explicitly and read it back; read back autocommit too.
pub fn configure(session: &mut Session, isolation: IsolationLevel, autocommit: bool) -> Result<()> {
    let sql = match isolation {
        IsolationLevel::ReadCommitted => "ALTER SESSION SET ISOLATION_LEVEL = READ COMMITTED",
        IsolationLevel::Snapshot => "ALTER SESSION SET ISOLATION_LEVEL = SERIALIZABLE",
        // G07 sessions are Oracle sessions; these levels exist only in MySQL.
        IsolationLevel::RepeatableRead
        | IsolationLevel::ReadUncommitted
        | IsolationLevel::Serializable => {
            bail!("G07 runs Oracle sessions, which have no {isolation:?} isolation")
        }
    };
    session.execute(sql, &[])?;
    ensure!(
        session.isolation_level() == isolation,
        "isolation read back {:?}, expected {isolation:?}",
        session.isolation_level()
    );
    ensure!(
        session.config().autocommit == autocommit,
        "autocommit read back {}, expected {autocommit}",
        session.config().autocommit
    );
    Ok(())
}

pub fn rows_of(exec: trixdb_sql::Execution) -> Result<Vec<Row>> {
    match exec.outcome {
        Outcome::Rows(cursor) => Ok(cursor.into_rows()?),
        other => bail!("expected rows, got {other:?}"),
    }
}

pub fn scalar_i64(session: &mut Session, sql: &str) -> Result<i64> {
    let rows = rows_of(session.execute(sql, &[])?)?;
    match rows.first().and_then(|r| r.values.first()) {
        Some(Value::Int64(v)) => Ok(*v),
        Some(Value::Decimal(n)) => n.to_i64().ok_or_else(|| anyhow!("non-integral scalar {n}")),
        other => bail!("unexpected scalar {other:?} for {sql}"),
    }
}

pub fn insert_all(session: &mut Session, sql: &str, rows: Vec<Vec<Value>>) -> Result<()> {
    let prepared = session.prepare(sql)?;
    for chunk in rows.chunks(2_000) {
        session
            .execute_many(&prepared, chunk)
            .map_err(|e| anyhow!("{e}"))?;
    }
    Ok(())
}

pub fn ddl(session: &mut Session, statements: &[String]) -> Result<()> {
    for s in statements {
        session.execute(s, &[]).map_err(|e| anyhow!("{s}: {e}"))?;
    }
    Ok(())
}

/// Create and fill `g07_pk`; verify count and column sum against the generator.
pub fn load_pk(session: &mut Session, seed: u64, rows: u64) -> Result<()> {
    ddl(
        session,
        &PK_DDL.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    )?;
    let all = (1..=rows as i64)
        .map(|id| pk_row(seed, id).to_vec())
        .collect();
    insert_all(
        session,
        "INSERT INTO g07_pk (id, grp, v, s) VALUES (:1, :2, :3, :4)",
        all,
    )?;
    session.commit()?;
    let count = scalar_i64(session, "SELECT COUNT(*) FROM g07_pk")?;
    ensure!(count == rows as i64, "loaded {count} rows, expected {rows}");
    let sum = scalar_i64(session, "SELECT SUM(v) FROM g07_pk")?;
    let expect: i64 = (1..=rows as i64)
        .map(|id| match pk_row(seed, id)[2] {
            Value::Int64(v) => v,
            _ => 0,
        })
        .sum();
    ensure!(sum == expect, "loaded v sum {sum}, expected {expect}");
    Ok(())
}

pub fn load_wide(session: &mut Session, seed: u64, cols: usize, rows: u64) -> Result<()> {
    ddl(session, &wide_ddl(cols))?;
    let marks: Vec<String> = (1..=cols).map(|i| format!(":{i}")).collect();
    let sql = format!("INSERT INTO g07_w{cols} VALUES ({})", marks.join(", "));
    insert_all(
        session,
        &sql,
        (1..=rows as i64)
            .map(|id| wide_row(seed, cols, id))
            .collect(),
    )?;
    session.commit()?;
    let count = scalar_i64(session, &format!("SELECT COUNT(*) FROM g07_w{cols}"))?;
    ensure!(count == rows as i64, "loaded {count} rows, expected {rows}");
    Ok(())
}

pub struct Scratch {
    pub dir: TempDir,
}

impl Scratch {
    /// A new empty directory under the scratch root; never reused within a run.
    pub fn unique_dir(&self, prefix: &str) -> Result<std::path::PathBuf> {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = self.dir.path().join(format!(
            "{prefix}-{}",
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    pub fn new() -> Result<Scratch> {
        Ok(Scratch {
            dir: tempfile::Builder::new().prefix("g07-").tempdir()?,
        })
    }
}

// ---------- wire ----------

#[cfg(feature = "wire")]
pub mod wire {
    use super::*;
    use oracle_rs::{Config as OracleConfig, Connection as OracleConnection};
    use trixdb::{Database, TnsHandle, TnsOptions};

    pub const USER: &str = "G07BENCH";
    pub const PASSWORD: &str = "g07-bench-local-pw";

    /// A self-owned loopback listener over its own database. The listener
    /// authenticates a real catalog user created through `bootstrap_admin`;
    /// no development fallback credential is enabled.
    pub struct WireFixture {
        pub rt: tokio::runtime::Runtime,
        pub db: Database,
        pub port: u16,
        handle: Option<TnsHandle>,
        pub _dir: Option<TempDir>,
    }

    impl WireFixture {
        pub fn start(file: bool) -> Result<WireFixture> {
            let dir = if file {
                Some(tempfile::Builder::new().prefix("g07-wire-").tempdir()?)
            } else {
                None
            };
            let db = match &dir {
                Some(d) => {
                    Database::open_with_options(d.path().join("wire.redb"), engine_options())?
                }
                None => Database::in_memory_with_options(engine_options())?,
            };
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?;
            let options = TnsOptions {
                bootstrap_admin: Some((USER.into(), PASSWORD.into())),
                ..TnsOptions::default()
            };
            let handle = rt
                .block_on(db.serve_tns_with_options("127.0.0.1:0", options))
                .map_err(|e| anyhow!("{e}"))?;
            let port = handle.local_addr().port();
            Ok(WireFixture {
                rt,
                db,
                port,
                handle: Some(handle),
                _dir: dir,
            })
        }

        /// A loader session in the wire user's schema, so wire clients see the tables.
        pub fn loader(&self, isolation: IsolationLevel, autocommit: bool) -> Result<Session> {
            let mut s = self.db.session_with(SessionConfig {
                autocommit,
                schema: USER.into(),
                user: USER.into(),
                ..SessionConfig::oracle()
            })?;
            configure(&mut s, isolation, autocommit)?;
            Ok(s)
        }

        pub fn connect(&self) -> Result<OracleConnection> {
            let mut last = None;
            for _ in 0..40 {
                match self
                    .rt
                    .block_on(OracleConnection::connect_with_config(OracleConfig::new(
                        "127.0.0.1",
                        self.port,
                        "TRIXDB",
                        USER,
                        PASSWORD,
                    ))) {
                    Ok(c) => return Ok(c),
                    Err(e) => {
                        last = Some(e);
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            }
            Err(anyhow!("oracle-rs could not connect: {last:?}"))
        }

        pub fn stop(mut self) {
            if let Some(h) = self.handle.take() {
                self.rt.block_on(h.stop());
            }
        }
    }

    pub fn row_i64(row: &oracle_rs::Row, index: usize) -> Option<i64> {
        use oracle_rs::Value as V;
        match row.get(index)? {
            V::Integer(v) => Some(*v),
            V::Number(v) => v.to_i64().ok(),
            V::String(v) => v.parse().ok(),
            _ => None,
        }
    }
}

//! One database in memory, with a MySQL session and an Oracle session on it.

mod script;

/// The programs of the guides are compiled and run by `cargo test`.
#[cfg(doctest)]
mod guides {
    #[doc = include_str!("../../../docs/getting-started.md")]
    struct GettingStarted;
    #[doc = include_str!("../../../docs/testing.md")]
    struct Testing;
    #[doc = include_str!("../../../docs/network.md")]
    struct Network;
    #[doc = include_str!("../../../docs/dialects.md")]
    struct Dialects;
    #[doc = include_str!("../../../docs/transactions.md")]
    struct Transactions;
    #[doc = include_str!("../../../docs/mysql.md")]
    struct MySql;
    #[doc = include_str!("../../../docs/storage.md")]
    struct Storage;
}

use serde_json::{Value as Json, json};
use trixdb::{
    ColumnMeta, DataType, Database, DbError, Dialect, Fault, Outcome, QueryCursor, Session,
    SessionConfig, Value, render_diagnostic,
};
use trixdb_core::datetime;

/// More rows than this are not read, so that a page never holds millions.
const ROWS: usize = 500;

pub struct Playground {
    mysql: Session,
    oracle: Session,
    /// Lists the tables without touching a transaction of the others.
    looks: Session,
    /// Whether the last script left changes that are not committed.
    unsaved: bool,
}

impl Playground {
    pub fn new() -> Result<Self, DbError> {
        let db = Database::in_memory()?;
        let mut oracle = db.session()?;
        // `SET SERVEROUTPUT ON`, which is a command of the client.
        oracle.program_output().enable(None);
        Ok(Self {
            mysql: db.session_with(SessionConfig::mysql())?,
            oracle,
            looks: db.session_with(SessionConfig::mysql())?,
            unsaved: false,
        })
    }

    /// Runs a script until its end or its first error. `clock` is in milliseconds.
    pub fn run(&mut self, dialect: Dialect, sql: &str, clock: fn() -> f64) -> Json {
        let session = match dialect {
            Dialect::MySql => &mut self.mysql,
            Dialect::Oracle => &mut self.oracle,
        };
        let mut results = Vec::new();
        match script::statements(dialect, sql) {
            Err(error) => results.push(json!({ "error": diagnostic(dialect, error) })),
            Ok(statements) => {
                for statement in statements {
                    let started = clock();
                    let outcome = one(session, dialect, &statement);
                    let failed = outcome.is_err();
                    let changes = |r: &Json| r["affected"].as_u64() > Some(0) || r["block"] == true;
                    self.unsaved |= outcome.as_ref().is_ok_and(changes);
                    self.unsaved &= session.in_transaction();
                    let mut result =
                        outcome.unwrap_or_else(|e| json!({ "error": diagnostic(dialect, e) }));
                    result["ms"] = json!(clock() - started);
                    result["sql"] = json!(statement);
                    let output = session.program_output();
                    let lines: Vec<String> = std::iter::from_fn(|| output.get_line().0).collect();
                    if !lines.is_empty() {
                        result["output"] = json!(lines);
                    }
                    results.push(result);
                    if failed {
                        break;
                    }
                }
            }
        }
        json!({ "results": results, "unsaved": self.unsaved })
    }

    /// The committed tables and views, with their columns and partitions.
    pub fn tables(&mut self) -> Result<Json, DbError> {
        let mut read = |sql: &str| -> Result<Vec<Vec<Option<String>>>, DbError> {
            Ok(self
                .looks
                .query(sql, &[])?
                .into_rows()?
                .into_iter()
                .map(|row| {
                    row.values
                        .iter()
                        .map(|v| text(v, &DataType::Bool))
                        .collect()
                })
                .collect())
        };
        let columns = read(
            "SELECT table_name, column_name FROM information_schema.columns \
             WHERE table_schema NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys') ORDER BY table_name, ordinal_position",
        )?;
        let partitions = read(
            "SELECT table_name, partition_name FROM information_schema.partitions \
             WHERE table_schema NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys') AND partition_name IS NOT NULL \
             ORDER BY table_name, partition_ordinal_position",
        )?;
        let mut tables: Vec<Json> = Vec::new();
        for column in columns {
            if tables.last().is_none_or(|t| t["name"] != json!(column[0])) {
                let of_table = partitions.iter().filter(|p| p[0] == column[0]);
                let parts: Vec<_> = of_table.map(|p| json!(p[1])).collect();
                tables.push(json!({ "name": column[0], "columns": [], "partitions": parts }));
            }
            let table = tables.last_mut().expect("just added");
            table["columns"]
                .as_array_mut()
                .expect("a list")
                .push(json!(column[1]));
        }
        Ok(json!(tables))
    }
}

fn one(session: &mut Session, dialect: Dialect, sql: &str) -> Result<Json, DbError> {
    Ok(match session.execute(sql, &[])?.outcome {
        Outcome::Rows(cursor) => rows(cursor, dialect)?,
        Outcome::Mutation(done) => json!({ "affected": done.affected }),
        Outcome::Call(call) => match call.results.into_iter().next_back() {
            Some(cursor) => rows(cursor, dialect)?,
            None => json!({ "affected": call.affected }),
        },
        Outcome::Command => json!({ "done": true }),
        Outcome::Plsql(_) => json!({ "block": true }),
    })
}

fn rows(mut cursor: QueryCursor, dialect: Dialect) -> Result<Json, DbError> {
    let columns: Vec<ColumnMeta> = cursor.columns().to_vec();
    let mut rows = Vec::new();
    let mut more = false;
    while let Some(row) = cursor.next_row()? {
        if rows.len() == ROWS {
            more = true;
            break;
        }
        let cells = row.values.iter().zip(&columns);
        rows.push(json!(
            cells
                .map(|(value, column)| shown(value, &column.data_type, dialect))
                .collect::<Vec<_>>()
        ));
    }
    let columns: Vec<Json> = columns
        .iter()
        .map(|c| json!({ "name": c.name, "number": is_number(&c.data_type) }))
        .collect();
    Ok(json!({ "columns": columns, "rows": rows, "more": more }))
}

fn is_number(ty: &DataType) -> bool {
    use DataType::*;
    matches!(
        ty,
        Bool | Int64
            | Unsigned { .. }
            | Year
            | Bit { .. }
            | Float32
            | Float64
            | Decimal { .. }
            | BinaryDecimal { .. }
    )
}

/// MySQL prints a decimal with all the digits of its column.
fn shown(value: &Value, ty: &DataType, dialect: Dialect) -> Option<String> {
    let text = text(value, ty)?;
    let DataType::Decimal {
        scale: Some(scale @ 1..),
        ..
    } = ty
    else {
        return Some(text);
    };
    if dialect == Dialect::Oracle || text.contains(['e', 'E']) {
        return Some(text);
    }
    let (whole, part) = text.split_once('.').unwrap_or((&text, ""));
    Some(format!("{whole}.{part:0<width$}", width = *scale as usize))
}

fn text(value: &Value, ty: &DataType) -> Option<String> {
    Some(match value {
        Value::Null => return None,
        Value::Bool(v) => u8::from(*v).to_string(),
        Value::Int64(v) => v.to_string(),
        Value::Float64(v) => v.to_string(),
        Value::Decimal(v) => v.to_string(),
        Value::Varchar(v) => v.clone(),
        Value::Timestamp(v) if matches!(ty, DataType::DateOnly) => datetime::date_to_string(*v),
        Value::Timestamp(v) => datetime::timestamp_to_string(*v),
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => datetime::timestamp_tz_to_string(*utc_micros, *offset_minutes),
        Value::Time(v) => datetime::time_to_string(*v),
        Value::IntervalYm(v) => datetime::interval_ym_to_string(*v),
        Value::IntervalDs(v) => datetime::interval_ds_to_string(*v),
        Value::Bytes(v) => {
            let shown = v.iter().take(64).map(|b| format!("{b:02X}"));
            let more = if v.len() > 64 { "…" } else { "" };
            format!("0x{}{more}", shown.collect::<String>())
        }
        Value::Uuid(v) => trixdb::Uuid::from_bytes(*v).to_string(),
    })
}

/// What a client of that database would be told.
fn diagnostic(dialect: Dialect, error: DbError) -> Json {
    let shown = render_diagnostic(dialect, &Fault::new(error, Default::default()));
    json!({ "code": shown.code, "state": shown.state, "text": shown.text })
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_namespace = performance, js_name = now)]
        fn now() -> f64;
    }

    #[wasm_bindgen]
    pub struct Playground(super::Playground);

    #[wasm_bindgen]
    impl Playground {
        #[wasm_bindgen(constructor)]
        pub fn new() -> Result<Playground, JsError> {
            console_error_panic_hook::set_once();
            Ok(Self(super::Playground::new()?))
        }

        /// What `Playground::run` returns, as JSON.
        pub fn run(&mut self, mysql: bool, sql: &str) -> String {
            let dialect = if mysql {
                trixdb::Dialect::MySql
            } else {
                trixdb::Dialect::Oracle
            };
            self.0.run(dialect, sql, now).to_string()
        }

        pub fn tables(&mut self) -> Result<String, JsError> {
            Ok(self.0.tables()?.to_string())
        }
    }
}

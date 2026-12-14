//! Leaf scan and in-memory vector executors.


use std::collections::VecDeque;
use std::sync::Arc;

use trixdb_core::{ColumnMeta, DbError, Row};

use super::Executor;

pub struct VecExec {
    schema: Vec<ColumnMeta>,
    rows: VecExecRows,
}

enum VecExecRows {
    Owned(VecDeque<Row>),
    Shared {
        rows: Arc<Vec<Row>>,
        position: usize,
    },
}

impl VecExec {
    pub fn new(schema: Vec<ColumnMeta>, rows: Vec<Row>) -> Self {
        Self {
            schema,
            rows: VecExecRows::Owned(rows.into()),
        }
    }

    /// Share immutable input rows with join planning. Rows are cloned only if
    /// execution actually reaches them, avoiding a second full up-front copy
    /// of the outer join input.
    pub fn shared(schema: Vec<ColumnMeta>, rows: Arc<Vec<Row>>) -> Self {
        Self {
            schema,
            rows: VecExecRows::Shared { rows, position: 0 },
        }
    }
}

impl Executor for VecExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        match &mut self.rows {
            VecExecRows::Owned(rows) => Ok(rows.pop_front()),
            VecExecRows::Shared { rows, position } => {
                let row = rows.get(*position).cloned();
                *position += usize::from(row.is_some());
                Ok(row)
            }
        }
    }
}


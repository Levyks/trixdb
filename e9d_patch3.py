path = "crates/trixdb-sql/src/session.rs"
src = open(path, encoding="utf-8").read()

# Replace the per-row dispatch loop in execute_many with a fast-path branch
# for single-row VALUES inserts plus the existing fallback loop.
old = """        let mut affected_total = 0u64;
        let mut failure: Option<crate::prepared::BatchFailure> = None;
        for (index, args) in rows.iter().enumerate() {
            match self.execute_prepared_inner(stmt, args).await {
                Ok(execution) => {
                    if let crate::prepared::Outcome::Mutation(mutation) = execution.outcome {
                        affected_total = affected_total.saturating_add(mutation.affected);
                    }
                }
                Err(error) => {
                    failure = Some(crate::prepared::BatchFailure { row: index, error });
                    break;
                }
            }
        }
        self.batch_scope = None;"""

new = """        let mut affected_total = 0u64;
        let mut failure: Option<crate::prepared::BatchFailure> = None;
        // E9d fast path: a single-row VALUES insert drives the whole batch
        // through one compiled program — table resolution, target columns and
        // default expressions compile once, and rows share one statement
        // scope instead of a full prepared dispatch per row. Eligibility is
        // exact; every other shape falls back to per-row dispatch.
        let insert_ast = match &stmt.inner.parsed.statement {
            Statement::Insert(insert) if batch_insert_eligible(insert) => Some(insert.clone()),
            _ => None,
        };
        if let Some(insert) = insert_ast {
            let layout = stmt.inner.parsed.bind_layout.clone();
            let batch_result = self.drive_insert_batch(&insert, rows, &layout).await;
            match batch_result {
                Ok(affected) => affected_total = affected,
                Err(batch_failure) => failure = Some(batch_failure),
            }
        } else {
            for (index, args) in rows.iter().enumerate() {
                match self.execute_prepared_inner(stmt, args).await {
                    Ok(execution) => {
                        if let crate::prepared::Outcome::Mutation(mutation) = execution.outcome {
                            affected_total = affected_total.saturating_add(mutation.affected);
                        }
                    }
                    Err(error) => {
                        failure = Some(crate::prepared::BatchFailure { row: index, error });
                        break;
                    }
                }
            }
        }
        self.batch_scope = None;"""
assert src.count(old) == 1, "loop"
src = src.replace(old, new)

# Driver methods before repair_pending_statement.
anchor = "    /// Repair a statement frame left behind by a cancelled execution and"
addition = '''    /// E9d batch driver: compile the insert program once, allocate hidden
    /// rowids in one block, then bind, evaluate and write each input row
    /// inside the caller's batch statement frame. The first failing row
    /// stops the batch with its exact index; undo of every earlier row is
    /// the caller's batch-frame rollback, matching per-row dispatch exactly.
    async fn drive_insert_batch(
        &mut self,
        insert: &sqlparser::ast::Insert,
        rows: &[Vec<Value>],
        layout: &crate::params::BindLayout,
    ) -> Result<u64, crate::prepared::BatchFailure> {
        let pinned = self
            .pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        let program = crate::dml::InsertProgram::compile(&pinned, &self.config, insert).map_err(
            |error| crate::prepared::BatchFailure { row: 0, error },
        )?;
        // Hidden rowids allocate in one block for the whole batch, exactly as
        // a multi-row VALUES statement allocates once per statement.
        let first_rowid = if program.needs_rowid && !rows.is_empty() {
            Some(
                crate::catalog::allocate_table_rowids(
                    &self.engine.inner.storage,
                    program.table.id,
                    u64::try_from(rows.len()).map_err(|_| crate::prepared::BatchFailure {
                        row: 0,
                        error: DbError::Internal("insert row count overflow".into()),
                    })?,
                )
                .await
                .map_err(|error| crate::prepared::BatchFailure { row: 0, error })?,
            )
        } else {
            None
        };
        let (cancel, signal) = crate::cancel::Cancel::new();
        self.cancel_handle.install(signal);
        let _slot_guard = CancelSlotGuard(Some(self.cancel_handle.clone()));
        let has_sequence = insert_values_has_sequence(insert);
        let mut affected = 0u64;
        for (index, args) in rows.iter().enumerate() {
            let row_result = self
                .drive_insert_batch_row(
                    insert,
                    &program,
                    &pinned,
                    args,
                    layout,
                    first_rowid,
                    index,
                    has_sequence,
                )
                .await;
            match row_result {
                Ok(()) => affected += 1,
                Err(error) => {
                    return Err(crate::prepared::BatchFailure { row: index, error });
                }
            }
            // Interval partitions created lazily by this row fold into the
            // transaction pin before the next row resolves its target.
            self.merge_additive_partitions();
        }
        let _ = cancel;
        Ok(affected)
    }

    #[allow(clippy::too_many_arguments)]
    async fn drive_insert_batch_row(
        &mut self,
        insert: &sqlparser::ast::Insert,
        program: &crate::dml::InsertProgram,
        pinned: &std::sync::Arc<crate::catalog::CatalogState>,
        args: &[Value],
        layout: &crate::params::BindLayout,
        first_rowid: Option<i64>,
        index: usize,
        has_sequence: bool,
    ) -> Result<(), DbError> {
        use crate::dml::InputCell;
        let Some(source) = &insert.source else {
            return Err(DbError::Syntax("INSERT requires a source query".into()));
        };
        let sqlparser::ast::SetExpr::Values(values) = source.body.as_ref() else {
            return Err(DbError::Unsupported(
                "batch fast path requires INSERT VALUES".into(),
            ));
        };
        let ast_row = &values.rows[0];
        if ast_row.content.len() != program.target_columns.len() {
            return Err(DbError::TypeMismatch(format!(
                "INSERT row has {} values but target expects {}",
                ast_row.content.len(),
                program.target_columns.len()
            )));
        }
        // Bind this row's values into the shared AST shape, then evaluate at
        // the row boundary. Sequence identities resolve once per row here —
        // binding rebuilds the tree per row — and allocation still happens
        // exactly once per row in first-use order (Q2.2).
        let mut binder = crate::expr::Binder::new(args, &self.config, layout);
        binder.allow_sequence_refs = true;
        let empty_scope = crate::expr::Scope::default();
        let mut cells: Vec<Option<crate::expr::BoundExpr>> = Vec::with_capacity(ast_row.content.len());
        for expr in &ast_row.content {
            if let sqlparser::ast::Expr::Identifier(ident) = expr
                && ident.quote_style.is_none()
                && ident.value.eq_ignore_ascii_case("DEFAULT")
            {
                cells.push(None);
                continue;
            }
            cells.push(Some(binder.bind(expr, &empty_scope)?));
        }
        let bound: Vec<crate::expr::BoundExpr> =
            cells.iter().filter_map(|cell| cell.clone()).collect();
        let bound = if has_sequence {
            crate::seqproj::resolve_dml_sequence_refs(bound, pinned)?
        } else {
            bound
        };
        let materialized = crate::seqproj::allocate_for_row_exprs(
            &self.engine.inner.storage,
            pinned,
            &bound,
            &mut self.sequence_currval,
        )
        .await?;
        let mut expr_iter = materialized.iter();
        let empty_row = Row::new(Vec::new());
        let mut input = Vec::with_capacity(ast_row.content.len());
        for cell in &cells {
            match cell {
                None => input.push(InputCell::DefaultKeyword),
                Some(_) => {
                    let expr = expr_iter.next().expect("one materialized per expr");
                    input.push(InputCell::Supplied(expr.eval(&empty_row, None)?));
                }
            }
        }
        let rowid = first_rowid.map(|first| {
            first
                .checked_add(i64::try_from(index).expect("batch row index fits i64"))
                .ok_or_else(|| DbError::Internal("rowid counter overflow".into()))
        }).transpose()?;
        let row = program
            .prepare_row(
                &self.engine.inner.storage,
                pinned,
                &input,
                rowid,
                &mut self.sequence_currval,
            )
            .await?;
        let txn = self.txn.as_mut().expect("batch transaction ensured");
        let partition = crate::rowstore::find_or_create_partition(
            txn,
            &self.engine.inner.storage,
            pinned,
            self.engine.inner.catalog.as_ref(),
            &program.table,
            &row,
        )
        .await?;
        crate::rowstore::write_row_and_indexes_visible(
            txn,
            pinned,
            &program.table,
            partition.id,
            &row,
        )?;
        Ok(())
    }

    /// Repair a statement frame left behind by a cancelled execution and'''
assert src.count(anchor) == 1, "anchor"
src = src.replace(anchor, addition, 1)

# Free functions at module scope: eligibility + sequence detection.
mod_anchor = "pub struct Session"
# Place helpers just before the Session impl block instead — use end of file append.
helpers = '''

/// E9d eligibility: exactly one VALUES row, no ordering/limit/fetch — the
/// shape `execute_many` rows bind into. Everything else uses per-row
/// dispatch.
fn batch_insert_eligible(insert: &sqlparser::ast::Insert) -> bool {
    let Some(source) = &insert.source else {
        return false;
    };
    if source.order_by.is_some() || source.limit_clause.is_some() || source.fetch.is_some() {
        return false;
    }
    matches!(
        source.body.as_ref(),
        sqlparser::ast::SetExpr::Values(values) if values.rows.len() == 1
    )
}

/// Conservative AST scan: does any VALUES expression mention a sequence
/// pseudocolumn? Batches without one skip per-row resolution entirely.
/// Anything that could hide a nested reference counts as sequence-bearing;
/// resolution on reference-free trees is a pass-through, so conservative
/// `true` is always correct.
fn insert_values_has_sequence(insert: &sqlparser::ast::Insert) -> bool {
    let Some(source) = &insert.source else {
        return false;
    };
    let sqlparser::ast::SetExpr::Values(values) = source.body.as_ref() else {
        return false;
    };
    fn might_be_sequence(expr: &sqlparser::ast::Expr) -> bool {
        match expr {
            sqlparser::ast::Expr::Value(_) | sqlparser::ast::Expr::Placeholder(_) => false,
            sqlparser::ast::Expr::Identifier(ident) => {
                ident.value.eq_ignore_ascii_case("NEXTVAL")
                    || ident.value.eq_ignore_ascii_case("CURRVAL")
            }
            _ => true,
        }
    }
    values
        .rows
        .iter()
        .any(|row| row.content.iter().any(might_be_sequence))
}
'''
src = src.rstrip() + helpers + "\n"
open(path, "w", encoding="utf-8", newline="\n").write(src)
print("part 3 done")

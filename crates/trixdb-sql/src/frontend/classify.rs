//! What a statement can do, computed once from its syntax tree (G03).
//!
//! One classifier serves every execution path: the session restrictions
//! (read-only session, `READ ONLY` transaction), the TNS read-only listener and
//! the nested statements of triggers and blocks all read the same [`Effects`].
//! The classification is conservative: whatever it does not recognize counts
//! as a write.

use crate::frontend::walk;
use std::ops::ControlFlow;

use sqlparser::ast::{Expr, Query, Select, Set, Statement, Visitor};

pub use trixdb_compiler_port::Effects;

/// What a statement is, computed once by the frontend that parsed it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Classification {
    /// What it can do.
    pub effects: Effects,
    /// Defines, alters or drops a definition, or gathers statistics.
    pub ddl: bool,
    /// Defines or drops a session-local temporary table.
    pub temporary_ddl: bool,
    /// Controls transaction boundaries.
    pub tx_control: bool,
    /// Mutates session-wide state.
    pub session_state: bool,
    /// Reports a row count.
    pub dml: bool,
    /// Asks for the rows it writes.
    pub returning: bool,
}

impl Classification {
    /// The classification of a statement the parser read.
    pub fn of(statement: &Statement) -> Self {
        Self {
            effects: classify(statement),
            ddl: matches!(
                statement,
                Statement::CreateTable(_)
                    | Statement::CreateView(_)
                    | Statement::CreateIndex(_)
                    | Statement::CreateSequence { .. }
                    | Statement::CreateDatabase { .. }
                    | Statement::CreateSchema { .. }
                    | Statement::Drop { .. }
                    | Statement::AlterTable(_)
                    | Statement::RenameTable(_)
                    | Statement::Truncate(_)
                    | Statement::Analyze(_)
            ),
            temporary_ddl: false,
            tx_control: matches!(
                statement,
                Statement::Commit { .. }
                    | Statement::Rollback { .. }
                    | Statement::StartTransaction { .. }
                    | Statement::Savepoint { .. }
                    | Statement::ReleaseSavepoint { .. }
                    | Statement::Set(Set::SetTransaction { .. })
            ),
            session_state: match statement {
                Statement::Use(_) | Statement::LockTables { .. } | Statement::UnlockTables => true,
                Statement::Set(Set::SingleAssignment { variable, .. }) => variable
                    .0
                    .last()
                    .and_then(|part| part.as_ident())
                    .is_some_and(|ident| ident.value.eq_ignore_ascii_case("autocommit")),
                _ => false,
            },
            dml: matches!(
                statement,
                Statement::Insert(_)
                    | Statement::Update(_)
                    | Statement::Delete(_)
                    | Statement::Merge(_)
            ),
            returning: match statement {
                Statement::Insert(insert) => insert.returning.is_some(),
                Statement::Update(update) => update.returning.is_some(),
                Statement::Delete(delete) => delete.returning.is_some(),
                Statement::Merge(merge) => matches!(
                    merge.output,
                    Some(sqlparser::ast::OutputClause::Returning { .. })
                ),
                _ => false,
            },
        }
    }
}

/// Classify one parsed statement.
pub fn classify(statement: &Statement) -> Effects {
    match statement {
        Statement::Commit { .. }
        | Statement::Rollback { .. }
        | Statement::Savepoint { .. }
        | Statement::ReleaseSavepoint { .. }
        | Statement::StartTransaction { .. }
        | Statement::LockTables { .. }
        | Statement::UnlockTables
        | Statement::Set(Set::SetTransaction { .. }) => Effects::NONE,
        Statement::Set(Set::SingleAssignment { variable, .. })
            if variable
                .0
                .last()
                .and_then(|part| part.as_ident())
                .is_some_and(|ident| ident.value.eq_ignore_ascii_case("autocommit")) =>
        {
            Effects::NONE
        }
        Statement::ShowTables { .. }
        | Statement::ShowColumns { .. }
        | Statement::ShowCreate { .. }
        | Statement::ShowStatus { .. }
        | Statement::ShowVariables { .. }
        | Statement::ShowCollation { .. }
        | Statement::ShowCharset(_)
        | Statement::ShowViews { .. } => Effects::read(),
        Statement::Query(_)
        | Statement::Insert(_)
        | Statement::Update(_)
        | Statement::Delete(_)
        | Statement::Merge(_) => scan(statement),
        // EXPLAIN plans the inner statement and never runs it: it takes no
        // locks and allocates nothing, but a statement that would write is
        // still a write.
        Statement::Explain { statement, .. } => {
            let mut inner = classify(statement);
            inner.locks_rows = false;
            inner.allocates_sequence = false;
            inner.reads = true;
            inner
        }
        // ANALYZE and DBMS_STATS gather the same in-memory statistics and are
        // admitted the same way: allowed in a read-only session. Oracle treats
        // ANALYZE as DDL (an implicit commit); this engine writes nothing, so
        // there is nothing to commit and none is run. No live reference run
        // covers that difference.
        Statement::Analyze(_) => Effects::statistics(),
        // Definitions.
        Statement::CreateTable(_)
        | Statement::CreateView(_)
        | Statement::CreateIndex(_)
        | Statement::CreateSequence { .. }
        | Statement::CreateDatabase { .. }
        | Statement::CreateSchema { .. }
        | Statement::Drop { .. }
        | Statement::AlterTable(_)
        | Statement::RenameTable(_)
        | Statement::Truncate(_) => Effects::schema(),
        _ => Effects::write(),
    }
}

/// Visit the whole tree of a query or DML statement.
fn scan(statement: &Statement) -> Effects {
    let mut scan = Scan {
        effects: Effects {
            reads: true,
            ..Effects::NONE
        },
    };
    let _ = walk::visit(statement, &mut scan);
    scan.effects
}

struct Scan {
    effects: Effects,
}

impl Visitor for Scan {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        if !query.locks.is_empty() {
            self.effects.locks_rows = true;
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<()> {
        // `SELECT ... INTO` stores its result.
        if select.into.is_some() {
            self.effects.writes = true;
            self.effects.changes_schema = true;
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<()> {
        // Reached for the statement itself and for the DML bodies of CTEs.
        match statement {
            Statement::Query(_) => {}
            Statement::Insert(_)
            | Statement::Update(_)
            | Statement::Delete(_)
            | Statement::Merge(_) => {
                self.effects.writes = true;
                self.effects.invokes_code = true;
            }
            _ => self.effects.writes = true,
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        match expr {
            Expr::CompoundIdentifier(parts)
                if parts.len() > 1
                    && parts
                        .last()
                        .is_some_and(|last| last.value.eq_ignore_ascii_case("nextval")) =>
            {
                self.effects.allocates_sequence = true;
            }
            Expr::Function(_) => self.effects.invokes_code = true,
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

//! What a statement can do, computed once from its syntax tree (G03).
//!
//! One classifier serves every execution path: the session restrictions
//! (read-only session, `READ ONLY` transaction), the TNS read-only listener and
//! the nested statements of triggers and blocks all read the same [`Effects`].
//! The classification is conservative: whatever it does not recognize counts
//! as a write.

use std::ops::ControlFlow;

use sqlparser::ast::{Expr, Query, Select, Set, Statement, Visit, Visitor};

/// The effects a statement can have, including those of nested queries, CTE
/// bodies and expressions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Effects {
    /// Reads rows.
    pub reads: bool,
    /// Inserts, updates or deletes rows (also through a view, and from a CTE
    /// body).
    pub writes: bool,
    /// Creates, alters or drops definitions, accounts or statistics.
    pub changes_schema: bool,
    /// Advances a sequence (`NEXTVAL`).
    pub allocates_sequence: bool,
    /// Takes row locks (`FOR UPDATE`, also in a subquery).
    pub locks_rows: bool,
    /// May run stored code: a function call, or a write that can fire triggers.
    pub invokes_code: bool,
}

impl Effects {
    pub const NONE: Effects = Effects {
        reads: false,
        writes: false,
        changes_schema: false,
        allocates_sequence: false,
        locks_rows: false,
        invokes_code: false,
    };

    /// Transaction control and session settings: nothing a restriction covers.
    pub const fn none() -> Effects {
        Self::NONE
    }

    /// Reads only.
    pub const fn read() -> Effects {
        Effects {
            reads: true,
            ..Self::NONE
        }
    }

    /// Runs stored code and nothing the code does not itself do: the effect of
    /// an anonymous block or `CALL`. Each statement inside is admitted on its
    /// own, so a restriction applies to what the code writes and not to the
    /// fact that it ran.
    pub const fn code() -> Effects {
        Effects {
            invokes_code: true,
            ..Self::NONE
        }
    }

    /// Gathers optimizer statistics (`ANALYZE`, `DBMS_STATS`). They are
    /// published in memory and nothing is written to storage, so no session or
    /// transaction restriction applies; it reads the table.
    pub const fn statistics() -> Effects {
        Effects {
            reads: true,
            ..Self::NONE
        }
    }

    /// A definition change.
    pub const fn schema() -> Effects {
        Effects {
            changes_schema: true,
            ..Self::NONE
        }
    }

    /// Whether a read-only session refuses it.
    #[inline]
    pub fn refused_by_read_only_session(&self) -> bool {
        self.writes || self.changes_schema || self.allocates_sequence || self.locks_rows
    }

    /// Whether a `READ ONLY` transaction refuses it. Oracle lets definition
    /// changes (which commit and end the transaction) and `NEXTVAL` through.
    #[inline]
    pub fn refused_by_read_only_transaction(&self) -> bool {
        self.writes || self.locks_rows
    }

    /// Whether running it changes anything a restriction protects.
    #[inline]
    pub fn has_effect(&self) -> bool {
        self.refused_by_read_only_session()
    }

    fn write() -> Effects {
        Effects {
            reads: true,
            writes: true,
            invokes_code: true,
            ..Self::NONE
        }
    }
}

/// What a statement is, computed once by the frontend that parsed it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Classification {
    /// What it can do.
    pub effects: Effects,
    /// Defines, alters or drops a definition, or gathers statistics.
    pub ddl: bool,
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
                Statement::Use(_) => true,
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
        | Statement::ShowCreate { .. } => Effects::read(),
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
    let _ = statement.visit(&mut scan);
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

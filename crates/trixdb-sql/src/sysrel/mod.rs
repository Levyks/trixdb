//! The engine side of the typed virtual relations (G14.D).
//!
//! Dictionary names, column shapes and rows belong to the frontend crates.
//! This module answers what they ask through [`RelationHost`] on the
//! statement's session, rights and snapshot, and turns an opened relation into
//! an operator.

use crate::dialect::BindConfigExt as _;
use std::sync::Arc;
use trixdb_frontend_support::walk;

use sqlparser::ast::Expr;
use trixdb_catalog::{
    CatalogState, CheckDef, ObjectRef, ProgramUnitDef, RelationCursor, RelationHost,
    RelationRequest, RelationSubject, TableDef, TriggerSummary, ViewDef, VirtualRelation,
    scan_partitions_visible,
};
use trixdb_core::{ColumnMeta, DbError, PartitionMeta, Row};
use trixdb_storage::Transaction;

use crate::dialect::BindConfig;
use crate::parser::normalize_ident;
use crate::security::Access;

/// The statement a scan runs for. `txn` is the frozen read position storage
/// scans use; `rights` names the subject whose visibility applies: the
/// session's user, or the owner of the stored unit running the statement.
pub struct ScanContext<'a> {
    pub catalog: &'a CatalogState,
    pub txn: &'a Transaction,
    pub session: &'a dyn BindConfig,
    pub catalog_pin: Option<Arc<CatalogState>>,
    pub cancel: trixdb_core::cancel::Cancel,
    pub rights: Arc<crate::rights::RightsContext>,
}

struct Host<'s, 'a> {
    ctx: &'s ScanContext<'a>,
    /// `None` is the unrestricted embedded owner.
    access: Option<Access<'s>>,
}

impl<'s, 'a> Host<'s, 'a> {
    /// A created user is held to the principal id it was authorized as, so a
    /// user dropped and created again under the same name is refused instead
    /// of being read as the unrestricted owner.
    fn new(ctx: &'s ScanContext<'a>) -> Result<Self, DbError> {
        let access = match &ctx.rights.rights.principal {
            None => None,
            Some(who) => Some(
                Access::of_subject(ctx.catalog, who.as_subject())
                    .ok_or_else(|| crate::rights::principal_gone(&who.name))?,
            ),
        };
        Ok(Self { ctx, access })
    }
}

impl RelationHost for Host<'_, '_> {
    fn user(&self) -> &str {
        let session = self.ctx.session;
        if session.user().is_empty() {
            session.schema()
        } else {
            session.user()
        }
    }

    fn current_schema(&self) -> &str {
        self.ctx.session.schema()
    }

    fn date_format(&self) -> Option<&str> {
        self.ctx.session.date_format()
    }

    fn timestamp_format(&self) -> Option<&str> {
        self.ctx.session.timestamp_format()
    }

    fn time_zone_minutes(&self) -> i16 {
        self.ctx.session.time_zone_minutes()
    }

    fn display_parameter(&self, name: &str) -> Option<&str> {
        self.ctx.session.display_parameter(name)
    }

    fn system_variables(&self, global: bool) -> Vec<(String, String)> {
        self.ctx.session.system_variables(global)
    }

    fn subject(&self) -> Option<RelationSubject<'_>> {
        self.access.as_ref().map(|access| RelationSubject {
            id: access.id(),
            is_dba: access.is_dba(),
            holders: access.holders(),
        })
    }

    fn sees(&self, object: &ObjectRef) -> bool {
        self.access
            .as_ref()
            .is_none_or(|access| access.sees(object))
    }

    fn view_is_valid(&self, view: &ViewDef) -> bool {
        crate::definitions::view_is_valid(self.ctx, view)
    }

    fn unit_is_valid(&self, unit: &Arc<ProgramUnitDef>) -> bool {
        crate::definitions::unit_is_valid(self.ctx.catalog, unit)
    }

    fn trigger_summary(&self, unit: &ProgramUnitDef) -> Option<TriggerSummary> {
        let header = crate::trigger::header(unit, &crate::stored::SqlTriggerCompiler).ok()?;
        Some(TriggerSummary {
            timing: match header.timing {
                trixdb_compiler_port::TriggerTiming::Before => "BEFORE",
                trixdb_compiler_port::TriggerTiming::After => "AFTER",
                trixdb_compiler_port::TriggerTiming::InsteadOf => "INSTEAD OF",
            },
            instead_of: header.timing == trixdb_compiler_port::TriggerTiming::InsteadOf,
            for_each_row: header.for_each_row,
            compound: header.compound.is_some(),
            before_statement: header
                .compound
                .is_some_and(|sections| sections.before_statement),
            before_row: header
                .compound
                .is_some_and(|sections| sections.before_each_row),
            after_row: header
                .compound
                .is_some_and(|sections| sections.after_each_row),
            after_statement: header
                .compound
                .is_some_and(|sections| sections.after_statement),
            fire_once: true,
            events: header
                .events
                .iter()
                .map(|(event, _)| event.as_str())
                .collect(),
            table: header.table.clone(),
            new_alias: header.new_alias.clone(),
            old_alias: header.old_alias.clone(),
            when: header.when.clone(),
            body: header.body.clone(),
        })
    }

    fn check_columns(&self, table: &TableDef, check: &CheckDef) -> Vec<String> {
        let creation = check.creation.as_ref().unwrap_or(&table.creation);
        let binding = crate::dialect::creation_binding(creation);
        let Ok(expr) = binding.frontend().parse_scalar_expression(&check.expr_sql) else {
            return Vec::new();
        };
        let mut columns = Vec::new();
        let _ = walk::visit_expressions(&expr, |node| {
            let ident = match node {
                Expr::Identifier(ident) => Some(ident),
                Expr::CompoundIdentifier(parts) => parts.last(),
                _ => None,
            };
            if let Some(ident) = ident {
                let name = normalize_ident(ident, binding.dialect());
                if table.column_index(&name).is_some() && !columns.contains(&name) {
                    columns.push(name);
                }
            }
            std::ops::ControlFlow::<()>::Continue(())
        });
        columns
    }

    fn partitions(&self, table: u32) -> Result<Vec<PartitionMeta>, DbError> {
        scan_partitions_visible(self.ctx.txn, self.ctx.catalog, table)
            .map(|parts| parts.into_owned())
    }

    fn table_row_count(&self, table: &TableDef) -> Result<Option<u64>, DbError> {
        let frozen = trixdb_storage::FrozenReadView::capture(self.ctx.txn);
        let partitions =
            trixdb_executor::partitions_for_scan(self.ctx.txn, self.ctx.catalog, table, &[], None)?;
        let needed = vec![false; table.columns.len()];
        let rows = trixdb_executor::scan_table_rows(
            &frozen,
            table,
            &partitions,
            &trixdb_ir::access::AccessPath::Full,
            Some(&needed),
            None,
            &self.ctx.cancel,
        )?;
        Ok(Some(rows.len() as u64))
    }
}

/// Run `f` with the principal-aware dictionary host for this statement. SHOW
/// statements use the same visibility decision as virtual dictionary scans.
pub(crate) fn with_host<T>(
    ctx: &ScanContext<'_>,
    f: impl FnOnce(&dyn RelationHost) -> Result<T, DbError>,
) -> Result<T, DbError> {
    let host = Host::new(ctx)?;
    f(&host)
}

/// Open `relation` for this statement and wrap it as an operator producing
/// `schema`. Without a pinned catalog the rows are produced at once, since the
/// cursor cannot read the borrowed cut after this call.
pub fn open_relation(
    parts: &[String],
    columns: Vec<ColumnMeta>,
    request: RelationRequest,
    ctx: &crate::frontend_compiler::ReadContext<'_, '_>,
) -> Result<Box<dyn trixdb_executor::operators::Executor>, DbError> {
    let relation = crate::dialect::Frontend::for_dialect(ctx.config.dialect())
        .virtual_relation(parts)
        .ok_or_else(|| DbError::TableNotFound(parts.join(".")))?;
    let scan_ctx = ScanContext {
        catalog: ctx.catalog,
        txn: ctx.txn,
        session: ctx.config,
        catalog_pin: ctx.catalog_pin.clone(),
        cancel: ctx.cancel.clone(),
        rights: crate::rights::concrete_plan_rights(&ctx.rights)?,
    };
    Ok(Box::new(open(
        relation.as_ref(),
        columns,
        &scan_ctx,
        request,
    )?))
}

pub(crate) fn open(
    relation: &dyn VirtualRelation,
    schema: Vec<ColumnMeta>,
    ctx: &ScanContext<'_>,
    request: RelationRequest,
) -> Result<VirtualScanExec, DbError> {
    let mut cursor = relation.open(ctx.catalog, &Host::new(ctx)?, request)?;
    let rows = match &ctx.catalog_pin {
        Some(pin) => Rows::Lazy(Arc::clone(pin), cursor),
        None => {
            let mut rows = Vec::new();
            while let Some(row) = cursor.next_row(ctx.catalog) {
                if rows.len().is_multiple_of(256) {
                    ctx.cancel.check()?;
                }
                rows.push(row);
            }
            Rows::Collected(rows.into_iter())
        }
    };
    Ok(VirtualScanExec {
        schema,
        rows,
        cancel: ctx.cancel.clone(),
        polled: 0,
    })
}

enum Rows {
    Lazy(Arc<CatalogState>, Box<dyn RelationCursor>),
    Collected(std::vec::IntoIter<Row>),
}

/// Operator over an opened virtual relation, so cancellation and byte budgets
/// apply as for storage scans.
pub(crate) struct VirtualScanExec {
    schema: Vec<ColumnMeta>,
    rows: Rows,
    cancel: trixdb_core::cancel::Cancel,
    polled: usize,
}

impl trixdb_executor::operators::Executor for VirtualScanExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut trixdb_executor::operators::RowBuf) -> Result<bool, DbError> {
        if self.polled.is_multiple_of(256) {
            self.cancel.check()?;
        }
        self.polled += 1;
        let row = match &mut self.rows {
            Rows::Lazy(catalog, cursor) => cursor.next_row(catalog),
            Rows::Collected(rows) => rows.next(),
        };
        match row {
            Some(row) => {
                *out.values_mut() = row.values;
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

//! One prepared-query execution entry for plans the physical program can run.
//!
//! `compile_and_execute_plan` is the production compiler: it optimizes a typed
//! plan, lowers a reusable [`trixdb_ir::Program`], and runs that program.
//! Prepared primary-key reads call it. Joins, windows, aggregation, index
//! ranges, and every other shape the program interpreter does not implement
//! stay on the volcano operators, reached from the same statement arm.

use std::sync::Arc;

use trixdb_core::cancel::Cancel;
use trixdb_core::{DataType, DbError, Domain, Row, Value};
use trixdb_executor::PointRead;
use trixdb_ir::controls::PlanControls;
use trixdb_ir::{
    BindKey, CompareOp, ExprId, ExprNode, ExprOp, ExprProps, OutputSlot, Plan, PlanProperties,
    Rel, RelId, RuntimeSlotFrame, SlotId, Validity,
};
use trixdb_core::domain::{CollationId, Comparison, ComparisonDomain};

use crate::catalog::{CatalogState, TableDef};
use crate::config::SessionConfig;

/// Compile `plan` and execute the lowered program.
///
/// Point reads use [`PointRead`], so a primary-key program runs against a
/// transaction or a snapshot. Operators that scan require a transaction and
/// return [`DbError::Unsupported`] when only a snapshot was supplied.
pub fn compile_and_execute_plan(
    plan: Plan,
    validity: Validity,
    controls: &PlanControls,
    params: &[Value],
    slots: &RuntimeSlotFrame,
    cancel: Cancel,
    memory_budget_bytes: u64,
    read: PointRead<'_>,
    catalog: &CatalogState,
) -> Result<Vec<Row>, DbError> {
    let optimized = trixdb_planner::optimize_plan(plan)?;
    let program = Arc::new(trixdb_planner::lower_plan(
        &optimized,
        catalog,
        validity,
        controls,
    )?);
    let mut exec = trixdb_executor::Execution::new(
        program,
        params,
        slots,
        cancel,
        memory_budget_bytes,
    );
    trixdb_executor::execute_program(&mut exec, read, catalog)
}

/// Run a primary-key point read through [`compile_and_execute_plan`].
///
/// `pk_values` are already probe-canonical (declared domain applied, no
/// lossy cast). NULL probes and probes that are not exactly representable
/// never reach this function; the caller falls back to a residual scan.
pub(crate) fn execute_primary_key(
    table: &TableDef,
    pk_values: &[Value],
    config: &SessionConfig,
    cancel: &Cancel,
    read: PointRead<'_>,
    catalog: &CatalogState,
) -> Result<Vec<Row>, DbError> {
    if pk_values.len() != table.primary_key.len() {
        return Err(DbError::Internal(format!(
            "primary key of {} has {} columns, but {} values were supplied",
            table.qualified_name(),
            table.primary_key.len(),
            pk_values.len()
        )));
    }
    let plan = pk_equality_plan(table, pk_values);
    let slots = RuntimeSlotFrame::default();
    compile_and_execute_plan(
        plan,
        validity_for(config, catalog),
        &PlanControls::default(),
        &[],
        &slots,
        cancel.clone(),
        config.operator_budget_bytes,
        read,
        catalog,
    )
}

fn validity_for(config: &SessionConfig, catalog: &CatalogState) -> Validity {
    Validity {
        engine_id: 0,
        bind: BindKey {
            dialect: config.dialect,
            schema: config.schema.clone(),
            empty_string_as_null: config.empty_string_as_null,
            date_format: config.date_format.clone(),
            timestamp_format: config.timestamp_format.clone(),
            time_zone_minutes: config.time_zone_minutes,
            time_zone_region: config.time_zone_region.clone(),
            routine_package: config.routine_package.clone(),
            semantics_version: 1,
        },
        catalog_generation: catalog.generation(),
        objects: Arc::from([]),
    }
}

fn pk_equality_plan(table: &TableDef, pk_values: &[Value]) -> Plan {
    let mut exprs = Vec::new();
    let mut predicate: Option<ExprId> = None;
    for (ordinal, &column_index) in table.primary_key.iter().enumerate() {
        let column = &table.columns[column_index];
        let input = push_expr(
            &mut exprs,
            ExprOp::Input(SlotId(column_index as u32)),
            column.data_type.clone(),
            column.nullable,
        );
        let probe = push_expr(
            &mut exprs,
            ExprOp::Constant(pk_values[ordinal].clone()),
            column.data_type.clone(),
            false,
        );
        let comparison = push_expr(
            &mut exprs,
            ExprOp::Compare {
                op: CompareOp::Eq,
                cmp: Comparison {
                    domain: ComparisonDomain::ExactNumeric,
                    collation: CollationId::Binary,
                    nulls_first: false,
                },
                left: input,
                right: probe,
            },
            DataType::Bool,
            true,
        );
        predicate = Some(match predicate {
            None => comparison,
            Some(previous) => push_expr(
                &mut exprs,
                ExprOp::Binary {
                    op: trixdb_ir::BinaryOp::And,
                    left: previous,
                    right: comparison,
                },
                DataType::Bool,
                true,
            ),
        });
    }
    let output_slots: Vec<SlotId> = (0..table.columns.len())
        .map(|index| SlotId(index as u32))
        .collect();
    let schema: Vec<OutputSlot> = table
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| OutputSlot {
            slot: SlotId(index as u32),
            name: column.name.clone(),
            data_type: column.data_type.clone(),
            domain: Domain::from_data_type_and_declared(&column.data_type, &column.declared),
            nullable: column.nullable,
            hidden: false,
        })
        .collect();
    Plan {
        nodes: vec![Rel::Scan {
            table_id: table.id,
            output_slots,
            predicate,
        }]
        .into_boxed_slice(),
        exprs: exprs.into_boxed_slice(),
        root: RelId(0),
        schema: Arc::from(schema),
        properties: PlanProperties {
            read_only: true,
            ..PlanProperties::default()
        },
    }
}

fn push_expr(exprs: &mut Vec<ExprNode>, op: ExprOp, data_type: DataType, nullable: bool) -> ExprId {
    let id = ExprId(exprs.len() as u32);
    exprs.push(ExprNode {
        op,
        data_type,
        nullable,
        props: ExprProps::default(),
    });
    id
}

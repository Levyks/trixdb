//! Source-pass regression cases for typed program lowering and execution.
//! Not executed during the source-only campaign.

use std::sync::Arc;

use trixdb_core::cancel::Cancel;
use trixdb_core::domain::{CollationId, Comparison, ComparisonDomain};
use trixdb_core::{DataType, Value};
use trixdb_ir::controls::PlanControls;
use trixdb_ir::{
    BinaryOp, BindKey, CompareOp, ExprId, ExprNode, ExprOp, ExprProps, ObjectVersion, OutputSlot,
    Plan, PlanProperties, ProgramOp, RangeBoundProgram, Rel, RelId, RuntimeSlotFrame, SlotId,
    Validity,
};
use trixdb_planner::lower_plan;
use trixdb_sql::{Engine, LanguageState, SessionConfig};

fn bind_key(config: &SessionConfig) -> BindKey {
    trixdb_sql::prepared::ContextFingerprint::from_config(&LanguageState::from_config(config))
        .to_bind_key()
}

fn validity(engine_id: u64, config: &SessionConfig, generation: u64) -> Validity {
    Validity {
        engine_id,
        bind: bind_key(config),
        catalog_generation: generation,
        objects: Arc::from(Vec::<ObjectVersion>::new()),
    }
}

fn push_expr(
    exprs: &mut Vec<ExprNode>,
    op: ExprOp,
    data_type: DataType,
    nullable: bool,
) -> ExprId {
    let id = ExprId(exprs.len() as u32);
    exprs.push(ExprNode {
        op,
        data_type,
        nullable,
        props: ExprProps::default(),
    });
    id
}

fn input_expr(exprs: &mut Vec<ExprNode>, column: usize) -> ExprId {
    push_expr(
        exprs,
        ExprOp::Input(SlotId(column as u32)),
        DataType::Int64,
        false,
    )
}

fn cmp_expr(
    exprs: &mut Vec<ExprNode>,
    op: CompareOp,
    left: ExprId,
    right: ExprId,
) -> ExprId {
    push_expr(
        exprs,
        ExprOp::Compare {
            op,
            cmp: Comparison {
                domain: ComparisonDomain::ExactNumeric,
                collation: CollationId::Binary,
                nulls_first: false,
            },
            left,
            right,
        },
        DataType::Bool,
        false,
    )
}

fn and_expr(exprs: &mut Vec<ExprNode>, left: ExprId, right: ExprId) -> ExprId {
    push_expr(
        exprs,
        ExprOp::Binary {
            op: BinaryOp::And,
            left,
            right,
        },
        DataType::Bool,
        false,
    )
}

fn scan_plan(
    table_id: u32,
    column_count: usize,
    predicate: ExprId,
    exprs: Vec<ExprNode>,
) -> Plan {
    let output_slots: Vec<SlotId> = (0..column_count).map(|i| SlotId(i as u32)).collect();
    let schema: Vec<OutputSlot> = (0..column_count)
        .map(|index| OutputSlot {
            slot: SlotId(index as u32),
            name: format!("C{index}"),
            data_type: DataType::Int64,
            domain: trixdb_core::Domain::from_data_type(&DataType::Int64).unwrap(),
            nullable: false,
            hidden: false,
        })
        .collect();
    Plan {
        nodes: vec![Rel::Scan {
            table_id,
            output_slots,
            predicate: Some(predicate),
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

fn program_contains_unique_get(program: &trixdb_ir::Program) -> bool {
    fn contains(op: &ProgramOp) -> bool {
        match op {
            ProgramOp::UniqueGet { .. } => true,
            ProgramOp::GuardedChoice { fast, fallback, .. } => contains(fast) || contains(fallback),
            ProgramOp::FilterProject { input, .. } => contains(input),
            _ => false,
        }
    }
    contains(&program.root)
}

fn program_contains_index_range(program: &trixdb_ir::Program) -> bool {
    fn contains(op: &ProgramOp) -> bool {
        match op {
            ProgramOp::IndexRange { .. } => true,
            ProgramOp::GuardedChoice { fast, fallback, .. } => contains(fast) || contains(fallback),
            ProgramOp::FilterProject { input, .. } => contains(input),
            _ => false,
        }
    }
    contains(&program.root)
}

#[test]
fn planner_lowers_typed_unique_get_and_runs_with_generic_parity() {
    let engine = Engine::in_memory().unwrap();
    let config = SessionConfig::oracle();
    let mut session = engine.session(config.clone());
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, email VARCHAR2(64) UNIQUE)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO items VALUES (1, 'a@example.com')", &[])
        .unwrap();
    session
        .execute("INSERT INTO items VALUES (2, 'b@example.com')", &[])
        .unwrap();
    session.commit().unwrap();

    let catalog = engine.catalog().pin();
    let table = catalog.table("DEFAULT", "ITEMS").unwrap();
    let email_col = table.column_index("EMAIL").unwrap();
    let mut exprs = Vec::new();
    let input = input_expr(&mut exprs, email_col);
    let probe = push_expr(
        &mut exprs,
        ExprOp::Bind(0),
        DataType::Varchar { max_len: None },
        true,
    );
    let predicate = cmp_expr(&mut exprs, CompareOp::Eq, input, probe);
    let plan = scan_plan(table.id, table.columns.len(), predicate, exprs);
    let proof = validity(engine.engine_id(), &config, catalog.generation());
    let specialized = lower_plan(&plan, &catalog, proof.clone(), &PlanControls::default())
        .expect("typed plan lowers");
    assert!(
        program_contains_unique_get(&specialized),
        "unique index equality must lower to UniqueGet (guarded for NULL safety)"
    );
    let generic = lower_plan(
        &plan,
        &catalog,
        proof.clone(),
        &PlanControls {
            generic_only: true,
            ..PlanControls::default()
        },
    )
    .expect("generic plan lowers");
    assert!(
        !program_contains_unique_get(&generic),
        "generic_only must force a base scan"
    );

    let txn = engine.storage().begin().unwrap();
    let params = [Value::Varchar("b@example.com".into())];
    let slots = RuntimeSlotFrame::default();
    let call = |program_plan: Plan, controls: &PlanControls| {
        trixdb_sql::compile_and_execute_plan(
            program_plan,
            proof.clone(),
            controls,
            &params,
            &slots,
            Cancel::never(),
            1 << 20,
            trixdb_executor::PointRead::Txn(&txn),
            &catalog,
        )
        .unwrap()
    };
    let specialized_rows = call(plan.clone(), &PlanControls::default());
    let generic_rows = call(
        plan,
        &PlanControls {
            generic_only: true,
            ..PlanControls::default()
        },
    );
    assert_eq!(specialized_rows.len(), 1);
    assert_eq!(specialized_rows[0].values[0], Value::Int64(2));
    assert_eq!(specialized_rows, generic_rows);
    drop(call);

    // A NULL probe takes the guarded fallback scan and matches no row.
    let null_rows = trixdb_sql::compile_and_execute_plan(
        {
            let mut exprs = Vec::new();
            let input = input_expr(&mut exprs, email_col);
            let probe = push_expr(
                &mut exprs,
                ExprOp::Bind(0),
                DataType::Varchar { max_len: None },
                true,
            );
            let predicate = cmp_expr(&mut exprs, CompareOp::Eq, input, probe);
            scan_plan(table.id, table.columns.len(), predicate, exprs)
        },
        proof,
        &PlanControls::default(),
        &[Value::Null],
        &slots,
        Cancel::never(),
        1 << 20,
        trixdb_executor::PointRead::Txn(&txn),
        &catalog,
    )
    .unwrap();
    assert!(null_rows.is_empty());
}

#[test]
fn planner_lowers_typed_index_range_and_applies_residual() {
    let engine = Engine::in_memory().unwrap();
    let config = SessionConfig::oracle();
    let mut session = engine.session(config.clone());
    session
        .execute(
            "CREATE TABLE codes (id NUMBER PRIMARY KEY, code NUMBER)",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE INDEX codes_code ON codes(code)", &[])
        .unwrap();
    for (id, code) in [(1i64, 10i64), (2, 20), (3, 30), (4, 40)] {
        session
            .execute(
                "INSERT INTO codes VALUES (:1, :2)",
                &[Value::Int64(id), Value::Int64(code)],
            )
            .unwrap();
    }
    session.commit().unwrap();

    let catalog = engine.catalog().pin();
    let table = catalog.table("DEFAULT", "CODES").unwrap();
    let code_col = table.column_index("CODE").unwrap();

    let mut exprs = Vec::new();
    let lower_input = input_expr(&mut exprs, code_col);
    let lower_probe = push_expr(&mut exprs, ExprOp::Bind(0), DataType::Int64, true);
    let lower = cmp_expr(&mut exprs, CompareOp::GtEq, lower_input, lower_probe);
    let upper_input = input_expr(&mut exprs, code_col);
    let upper_probe = push_expr(&mut exprs, ExprOp::Bind(1), DataType::Int64, true);
    let upper = cmp_expr(&mut exprs, CompareOp::Lt, upper_input, upper_probe);
    let predicate = and_expr(&mut exprs, lower, upper);
    let plan = scan_plan(table.id, table.columns.len(), predicate, exprs);
    let proof = validity(engine.engine_id(), &config, catalog.generation());
    let program = lower_plan(&plan, &catalog, proof.clone(), &PlanControls::default())
        .expect("range lowers");
    assert!(
        program_contains_index_range(&program),
        "leading-column range predicate must lower to IndexRange"
    );
    match &program.root {
        ProgramOp::IndexRange { range, .. } => {
            let trixdb_ir::RangeProgram {
                eq, lower, upper, ..
            } = range;
            assert!(eq.is_none());
            assert!(matches!(
                lower,
                Some(RangeBoundProgram {
                    inclusive: true,
                    ..
                })
            ));
            assert!(matches!(
                upper,
                Some(RangeBoundProgram {
                    inclusive: false,
                    ..
                })
            ));
        }
        other => panic!("expected IndexRange root, got {other:?}"),
    }

    let txn = engine.storage().begin().unwrap();
    let params = [Value::Int64(20), Value::Int64(40)];
    let slots = RuntimeSlotFrame::default();
    let specialized = trixdb_sql::compile_and_execute_plan(
        plan.clone(),
        proof.clone(),
        &PlanControls::default(),
        &params,
        &slots,
        Cancel::never(),
        1 << 20,
        trixdb_executor::PointRead::Txn(&txn),
        &catalog,
    )
    .unwrap();
    let generic = trixdb_sql::compile_and_execute_plan(
        plan,
        proof,
        &PlanControls {
            generic_only: true,
            ..PlanControls::default()
        },
        &params,
        &slots,
        Cancel::never(),
        1 << 20,
        trixdb_executor::PointRead::Txn(&txn),
        &catalog,
    )
    .unwrap();
    assert_eq!(specialized.len(), 2);
    assert_eq!(generic.len(), 2);
    let mut specialized_ids: Vec<Value> = specialized
        .iter()
        .map(|row| row.values[0].clone())
        .collect();
    let mut generic_ids: Vec<Value> = generic.iter().map(|row| row.values[0].clone()).collect();
    specialized_ids.sort_by_key(|v| format!("{v:?}"));
    generic_ids.sort_by_key(|v| format!("{v:?}"));
    assert_eq!(specialized_ids, generic_ids);
}

#[test]
fn verifier_rejects_cycles_and_forward_expression_references() {
    let mut exprs = Vec::new();
    let input = input_expr(&mut exprs, 0);
    let probe = push_expr(&mut exprs, ExprOp::Bind(0), DataType::Int64, true);
    let predicate = cmp_expr(&mut exprs, CompareOp::Eq, input, probe);
    let mut cyclic = scan_plan(1, 1, predicate, exprs.clone());
    cyclic.nodes = vec![Rel::Filter {
        input: RelId(0),
        predicate,
    }]
    .into_boxed_slice();
    assert!(trixdb_ir::verify_plan(&cyclic).is_err());

    // A child above its parent would break one-pass property inference.
    exprs[input.0 as usize].op = ExprOp::IsNull {
        expr: predicate,
        negated: false,
    };
    assert!(trixdb_ir::verify_plan(&scan_plan(1, 1, predicate, exprs)).is_err());
}

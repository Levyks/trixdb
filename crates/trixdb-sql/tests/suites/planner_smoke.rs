#[allow(unused_imports)]
use sqlparser::ast::Statement;
use trixdb_core::Dialect;
use trixdb_core::{DataType, Row, Value};
use trixdb_executor::operators::collect;
use trixdb_sql::SessionConfig;
use trixdb_sql::catalog::{Catalog, ColumnDef, TableDef};
use trixdb_sql::config::CreationContextExt as _;
use trixdb_sql::planner::{ReadContext, plan_query};
use trixdb_sql::rowstore::write_row_and_indexes;
use trixdb_storage::Storage;

fn table(id: u32, name: &str, columns: Vec<ColumnDef>, primary_key: Vec<usize>) -> TableDef {
    TableDef {
        id,
        schema: "DEFAULT".into(),
        spelling: String::new(),
        name: name.into(),
        columns,
        primary_key,
        indexes: Vec::new(),
        partition: None,
        creation: trixdb_sql::config::CreationContext::capture(&trixdb_sql::LanguageState::oracle()),
        checks: Vec::new(),
        foreign_keys: Vec::new(),
        definition_version: 1,
        dependencies: Vec::new(),
    }
}

fn visible(name: &str, data_type: DataType) -> ColumnDef {
    ColumnDef::visible(name, data_type, true).unwrap()
}

fn config() -> SessionConfig {
    SessionConfig {
        dialect: Dialect::Oracle,
        schema: "DEFAULT".into(),
        empty_string_as_null: true,
        autocommit: false,
        operator_budget_bytes: 1 << 30,
        ..SessionConfig::oracle()
    }
}

fn seed() -> (Storage, Catalog) {
    let storage = Storage::in_memory().unwrap();
    let catalog = Catalog::default();
    let dept = table(
        1,
        "DEPT",
        vec![
            visible("ID", DataType::Int64),
            visible("NAME", DataType::Varchar { max_len: None }),
        ],
        vec![0],
    );
    let emp = table(
        2,
        "EMP",
        vec![
            visible("ID", DataType::Int64),
            visible("DEPT_ID", DataType::Int64),
            visible("NAME", DataType::Varchar { max_len: None }),
            visible("SALARY", DataType::Int64),
        ],
        vec![0],
    );
    let mut txn = storage.begin().unwrap();
    for (id, name) in [(1, "ENG"), (2, "OPS")] {
        write_row_and_indexes(
            &mut txn,
            &dept,
            0,
            &[Value::Int64(id), Value::Varchar(name.into())],
        )
        .unwrap();
    }
    for (id, dept_id, name, salary) in [(1, 1, "a", 10), (2, 1, "b", 20), (3, 2, "c", 40)] {
        write_row_and_indexes(
            &mut txn,
            &emp,
            0,
            &[
                Value::Int64(id),
                Value::Int64(dept_id),
                Value::Varchar(name.into()),
                Value::Int64(salary),
            ],
        )
        .unwrap();
    }
    txn.commit().unwrap();
    catalog.insert_table_cache(dept);
    catalog.insert_table_cache(emp);
    (storage, catalog)
}

fn query_rows(storage: &Storage, catalog: &Catalog, sql: &str) -> Vec<Row> {
    let txn = storage.begin().unwrap();
    let cfg = trixdb_sql::LanguageState::from_config(&config());
    let state = catalog.pin();
    let query = sqlparser::parser::Parser::parse_sql(trixdb_sql::dialect::oracle::grammar_dialect(), sql)
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    let Statement::Query(query) = query else {
        panic!("not a query");
    };
    let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(&txn));
    let ctx = ReadContext {
        txn: &txn,
        frozen: &frozen,
        catalog: &state,
        config: &cfg,
        binds: &[],
        layout: trixdb_sql::frontend::bind::BindLayout::empty(),
        partition_trace: None,
        explain_only: false,
        view_path: &[],
        instr: None,
        cancel: trixdb_core::cancel::Cancel::never(),
        subquery_outer: None,
        outer_used_out: None,
        storage: None,
        catalog_pin: None,
        pending_stat_churn: None,
        for_update: None,
        row_locks: &[],
        cte_rows: &[],
        rights: trixdb_sql::rights::RightsContext::trusted(state.clone()),
        virtual_relation: trixdb_sql::sysrel::open_relation,
        subquery_runner: trixdb_sql::subquery_runner::build_subquery_runner,
        slots: None,
        routine_host: None,
    };
    let (_, rows) = collect(plan_query(&query, &ctx).unwrap().exec).unwrap();
    txn.rollback();
    rows
}

#[test]
fn planner_filters_projects_sorts_and_limits() {
    let (storage, catalog) = seed();
    let rows = query_rows(
        &storage,
        &catalog,
        "SELECT name, salary FROM emp WHERE salary >= 20 ORDER BY salary DESC FETCH FIRST 1 ROWS ONLY",
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].values,
        vec![Value::Varchar("c".into()), Value::Int64(40)]
    );
}

#[test]
fn planner_joins_groups_and_aggregates() {
    let (storage, catalog) = seed();
    let rows = query_rows(
        &storage,
        &catalog,
        "SELECT d.name, COUNT(*) AS n, SUM(e.salary) AS total \
         FROM emp e JOIN dept d ON d.id = e.dept_id \
         GROUP BY d.name ORDER BY total DESC",
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].values[0], Value::Varchar("OPS".into()));
    assert_eq!(rows[0].values[1], Value::Int64(1));
    assert_eq!(rows[0].values[2], Value::Int64(40));
    assert_eq!(rows[1].values[1], Value::Int64(2));
}

#[test]
fn planner_dual_and_oracle_empty_string() {
    let storage = Storage::in_memory().unwrap();
    let catalog = Catalog::default();
    let rows = query_rows(&storage, &catalog, "SELECT NVL('', 'fallback') FROM DUAL");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].values, vec![Value::Varchar("fallback".into())]);
}

#[test]
fn planner_uses_rownum_before_ordering() {
    let (storage, catalog) = seed();
    let rows = query_rows(
        &storage,
        &catalog,
        "SELECT name FROM emp WHERE ROWNUM <= 1 ORDER BY name DESC",
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].values, vec![Value::Varchar("a".into())]);
}

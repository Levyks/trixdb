#![cfg(feature = "test-support")]

use trixdb_core::Value;
use trixdb_engine::result::Outcome;
use trixdb_sql::{Engine, EngineExt, SessionConfig};

#[test]
fn prepared_projected_binds_reuse_specializations_without_mixing_types() {
    use trixdb_core::{DataType, Domain};
    use trixdb_engine::result::BoundParam;

    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    let prepared = session.prepare("SELECT :1 FROM DUAL").unwrap();
    let types = [DataType::Int64, DataType::Varchar { max_len: None }];
    session.reset_plan_stats();
    for _ in 0..5 {
        for ty in &types {
            let bind = BoundParam::null(Domain::from_data_type(ty).unwrap());
            let execution = session.execute_prepared_bound(&prepared, &[bind]).unwrap();
            let Outcome::Rows(cursor) = execution.outcome else {
                panic!("expected rows")
            };
            assert_eq!(&cursor.columns()[0].data_type, ty);
            assert_eq!(cursor.into_rows().unwrap()[0].values, vec![Value::Null]);
        }
    }
    assert_eq!(session.plan_stats().program_compiles, 2);

    let other = Engine::in_memory().unwrap();
    let mut other_session = other.session(SessionConfig::oracle());
    let bind = BoundParam::null(Domain::from_data_type(&types[0]).unwrap());
    assert!(
        other_session
            .execute_prepared_bound(&prepared, &[bind])
            .is_err()
    );

    session
        .execute("CREATE TABLE typed_items(id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    let table_query = session
        .prepare("SELECT id FROM typed_items WHERE id = :1")
        .unwrap();
    let bind = || BoundParam::null(Domain::from_data_type(&types[0]).unwrap());
    let execution = session
        .execute_prepared_bound(&table_query, &[bind()])
        .unwrap();
    drop(execution);
    session.execute("DROP TABLE typed_items", &[]).unwrap();
    session
        .execute("CREATE TABLE typed_items(id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    assert!(
        session
            .execute_prepared_bound(&table_query, &[bind()])
            .is_err()
    );
}

#[test]
fn typed_specializations_share_the_statement_cache_byte_budget() {
    use trixdb_core::{DataType, Domain};
    use trixdb_engine::result::BoundParam;

    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    let bind = || BoundParam::null(Domain::from_data_type(&DataType::Int64).unwrap());
    let sql =
        |id: usize, padding: usize| format!("SELECT :1 FROM DUAL /*{id}{}*/", "x".repeat(padding));
    let mut handles = Vec::new();
    for id in 0..4 {
        let handle = session.prepare(&sql(id, 60_000)).unwrap();
        drop(session.execute_prepared_bound(&handle, &[bind()]).unwrap());
        handles.push(handle);
        let stats = session.statement_cache_stats();
        assert!(stats.bytes <= 2 * 1024 * 1024);
        assert!(stats.entries <= 128);
    }
    session.reset_plan_stats();
    drop(
        session
            .execute_prepared_bound(&handles[3], &[bind()])
            .unwrap(),
    );
    assert_eq!(
        session.plan_stats().program_compiles,
        0,
        "recent specialization survives"
    );
    drop(
        session
            .execute_prepared_bound(&handles[0], &[bind()])
            .unwrap(),
    );
    assert_eq!(
        session.plan_stats().program_compiles,
        1,
        "old specialization was evicted"
    );

    let oversized = session.prepare(&sql(9, 200_000)).unwrap();
    session.reset_plan_stats();
    for _ in 0..2 {
        drop(
            session
                .execute_prepared_bound(&oversized, &[bind()])
                .unwrap(),
        );
        assert!(session.statement_cache_stats().bytes <= 2 * 1024 * 1024);
    }
    assert_eq!(
        session.plan_stats().program_compiles,
        2,
        "oversized specializations are not retained"
    );
}

#[test]
fn raw_typed_query_and_execute_share_validated_specializations() {
    use trixdb_core::{DataType, Domain};
    use trixdb_engine::{StatementRef, result::BoundParam};

    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    let bind = || BoundParam::null(Domain::from_data_type(&DataType::Int64).unwrap());
    session
        .execute("CREATE TABLE typed_raw(id NUMBER)", &[])
        .unwrap();
    let sql = StatementRef::Sql("SELECT :1 FROM typed_raw");
    session.reset_plan_stats();
    drop(session.query_statement_ref(sql, &[bind()]).unwrap());
    drop(session.execute_statement_ref(sql, &[bind()]).unwrap());
    assert_eq!(session.plan_stats().program_compiles, 1);
    session.execute("DROP TABLE typed_raw", &[]).unwrap();
    session
        .execute("CREATE TABLE typed_raw(id NUMBER)", &[])
        .unwrap();
    session.reset_plan_stats();
    drop(session.query_statement_ref(sql, &[bind()]).unwrap());
    drop(session.execute_statement_ref(sql, &[bind()]).unwrap());
    assert_eq!(session.plan_stats().program_compiles, 1);
}

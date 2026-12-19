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
            let Outcome::Rows(cursor) = execution.outcome else { panic!("expected rows") };
            assert_eq!(&cursor.columns()[0].data_type, ty);
            assert_eq!(cursor.into_rows().unwrap()[0].values, vec![Value::Null]);
        }
    }
    assert_eq!(session.plan_stats().program_compiles, 2);

    let other = Engine::in_memory().unwrap();
    let mut other_session = other.session(SessionConfig::oracle());
    let bind = BoundParam::null(Domain::from_data_type(&types[0]).unwrap());
    assert!(other_session.execute_prepared_bound(&prepared, &[bind]).is_err());

    session.execute("CREATE TABLE typed_items(id NUMBER PRIMARY KEY)", &[]).unwrap();
    let table_query = session.prepare("SELECT id FROM typed_items WHERE id = :1").unwrap();
    let bind = || BoundParam::null(Domain::from_data_type(&types[0]).unwrap());
    let execution = session.execute_prepared_bound(&table_query, &[bind()]).unwrap();
    drop(execution);
    session.execute("DROP TABLE typed_items", &[]).unwrap();
    session.execute("CREATE TABLE typed_items(id NUMBER PRIMARY KEY)", &[]).unwrap();
    assert!(session.execute_prepared_bound(&table_query, &[bind()]).is_err());
}


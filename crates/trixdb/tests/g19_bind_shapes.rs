//! Parameter shape and declared bind type regression cases (G19.A/B).
//! Not executed during the source-only campaign.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{
    BoundParam, DataType, Database, Domain, StatementRef, Value, query_one, query_scalar,
};

#[test]
fn tuples_arrays_and_slices_bind_positionally() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    s.execute(
        "CREATE TABLE t (id NUMBER PRIMARY KEY, note VARCHAR2(10))",
        &[],
    )
    .unwrap();
    s.execute("INSERT INTO t VALUES (1, 'a')", &[]).unwrap();
    s.execute("INSERT INTO t VALUES (2, 'b')", &[]).unwrap();
    let by_tuple: i64 = query_scalar(
        &mut s,
        "SELECT id FROM t WHERE id = :1 AND note = :2",
        (1_i64, "a"),
    )
    .unwrap();
    assert_eq!(by_tuple, 1);
    let ids = [1_i64, 2_i64];
    for count in [
        query_scalar::<_, _, i64>(
            &mut s,
            "SELECT COUNT(*) FROM t WHERE id IN (:1, :2)",
            [1_i64, 2],
        )
        .unwrap(),
        query_scalar::<_, _, i64>(
            &mut s,
            "SELECT COUNT(*) FROM t WHERE id IN (:1, :2)",
            &ids[..],
        )
        .unwrap(),
    ] {
        assert_eq!(count, 2);
    }
}

#[test]
fn a_projected_bind_reports_its_declared_type() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    let row = query_one(
        &mut s,
        "SELECT :1, :2 FROM DUAL",
        vec![
            BoundParam::null(Domain::from_data_type(&DataType::Int64).unwrap()),
            BoundParam::value(Value::Timestamp(0)).with_data_type(DataType::Date),
        ],
    )
    .unwrap();
    assert_eq!(row.schema[0].data_type, DataType::Int64);
    assert_eq!(row.schema[1].data_type, DataType::Date);
    let prepared = s.prepare("SELECT :1 FROM DUAL").unwrap();
    let cursor = s
        .query_statement_ref(
            StatementRef::Prepared(&prepared),
            &[BoundParam::value(Value::Int64(7)).with_data_type(DataType::Int64)],
        )
        .unwrap();
    assert_eq!(cursor.schema()[0].data_type, DataType::Int64);
}




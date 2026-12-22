//! The public database, session and transaction API (G18.A/B, G19.A/C/D).

#[allow(unused_imports)]
use std::num::NonZeroUsize;

use trixdb::{
    BatchMode, BindKind, BoundParam, DataType, Database, DbError, Decimal, Domain, Durability,
    LendingCursor, MemoryTemplate, OwnedBind, Param, Prepared, SessionConfig, Value, ValueRef,
    params, params_bound, query_one, query_optional, query_optional_scalar, query_scalar,
};

/// The page cache is a setting of one opening of the file, not of the file:
/// a store reads and writes alike with none to speak of and with more than it
/// fills.
#[test]
fn a_file_opens_with_any_page_cache() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    for (opened, bytes) in [0, 64 << 10, 1 << 30, 0].into_iter().enumerate() {
        let db = Database::builder()
            .page_cache_bytes(bytes)
            .open(&path)
            .unwrap();
        let mut session = db.session_with(SessionConfig::mysql()).unwrap();
        if opened == 0 {
            session
                .execute("CREATE TABLE t (id INT PRIMARY KEY, pad VARCHAR(200))", &[])
                .unwrap();
        }
        for id in 0..500 {
            session
                .execute(
                    "INSERT INTO t VALUES (?, REPEAT('x', 200))",
                    &[Value::Int64(opened as i64 * 500 + id)],
                )
                .unwrap();
        }
        let count: i64 = query_scalar(
            &mut session,
            "SELECT COUNT(*) FROM t WHERE LENGTH(pad) = 200",
            params![],
        )
        .unwrap();
        assert_eq!(count, (opened as i64 + 1) * 500);
        drop(session);
        db.close().unwrap();
    }
}

#[test]
fn builder_validates_defaults_and_shortcuts_are_coherent() {
    let db = Database::builder()
        .durability(Durability::Immediate)
        .retention_janitor_interval(None)
        .unique_build_budget(4096)
        .in_memory()
        .unwrap();
    assert_eq!(db.active_sessions(), 0);
    assert!(
        Database::builder()
            .unique_build_budget(0)
            .in_memory()
            .is_err()
    );
    assert!(
        Database::builder()
            .retention_janitor_interval(Some(std::time::Duration::ZERO))
            .in_memory()
            .is_err()
    );
    assert!(
        Database::builder()
            .durability(Durability::None)
            .in_memory()
            .is_err()
    );
    let shortcut = Database::in_memory().unwrap();
    assert!(!shortcut.is_shutdown());
    let _template: MemoryTemplate = shortcut.memory_template().unwrap();
}

#[test]
fn clone_shares_state_while_template_fork_is_independent() {
    let db = Database::builder().in_memory().unwrap();
    {
        let mut s = db.session().unwrap();
        s.execute("CREATE TABLE t (id NUMBER PRIMARY KEY, v NUMBER)", &[])
            .unwrap();
        s.execute("INSERT INTO t VALUES (1, 10)", &[]).unwrap();
        s.commit().unwrap();
    }
    let alias = db.clone();
    let template = db.memory_template().unwrap();
    let child = template.fork().unwrap();
    let mut parent = alias.session().unwrap();
    parent
        .execute("UPDATE t SET v = 99 WHERE id = 1", &[])
        .unwrap();
    parent.commit().unwrap();
    let mut alias_view = db.session().unwrap();
    let parent_value: i64 =
        query_scalar(&mut alias_view, "SELECT v FROM t WHERE id = 1", params!()).unwrap();
    assert_eq!(parent_value, 99);
    let mut child_view = child.session().unwrap();
    let child_value: i64 =
        query_scalar(&mut child_view, "SELECT v FROM t WHERE id = 1", params!()).unwrap();
    assert_eq!(child_value, 10, "fork owns independent mutable state");
}

#[test]
fn close_flushes_but_keeps_live_handles_and_shutdown_stops_new_sessions() {
    let db = Database::builder().in_memory().unwrap();
    let alias = db.clone();
    let mut live = db.session().unwrap();
    live.execute("CREATE TABLE c (id NUMBER)", &[]).unwrap();
    live.execute("INSERT INTO c VALUES (1)", &[]).unwrap();
    live.commit().unwrap();
    db.close().unwrap();
    assert!(!alias.is_shutdown());
    let mut still = alias.session_with(SessionConfig::oracle()).unwrap();
    let count: i64 = query_scalar(&mut still, "SELECT COUNT(*) FROM c", params!()).unwrap();
    assert_eq!(count, 1);

    let db2 = Database::builder().in_memory().unwrap();
    let clone2 = db2.clone();
    let mut opened = db2.session().unwrap();
    opened
        .execute("CREATE TABLE s (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    opened.execute("INSERT INTO s VALUES (1)", &[]).unwrap();
    opened.commit().unwrap();
    db2.shutdown().unwrap();
    assert!(clone2.is_shutdown());
    assert!(matches!(
        clone2.session_with(SessionConfig::oracle()),
        Err(DbError::Unsupported(_))
    ));
    // An already-open session keeps its authoritative transaction state.
    let value: i64 = query_scalar(&mut opened, "SELECT id FROM s", params!()).unwrap();
    assert_eq!(value, 1);
}

#[test]
fn session_options_and_authenticated_principal_api() {
    let db = Database::builder().in_memory().unwrap();
    db.ensure_bootstrap_admin("ADMIN", "pw_one").unwrap();
    let lease = db.authenticate("ADMIN", "pw_one").unwrap();
    assert_eq!(lease.user(), "ADMIN");
    assert!(db.authenticate("ADMIN", "wrong").is_err());
    let mut admin = db
        .session_authenticated(
            lease,
            SessionConfig {
                schema: "ADMIN".into(),
                ..SessionConfig::oracle()
            },
        )
        .unwrap();
    let one: i64 = query_scalar(&mut admin, "SELECT 1 FROM DUAL", params!()).unwrap();
    assert_eq!(one, 1);

    let mut read_only = db
        .session_with(SessionConfig {
            read_only: true,
            ..SessionConfig::oracle()
        })
        .unwrap();
    assert!(read_only.config().schema == "DEFAULT");
    assert!(
        read_only
            .execute("CREATE TABLE nope (id NUMBER)", &[])
            .is_err()
    );
    assert!(matches!(
        db.session_with(SessionConfig {
            schema: String::new(),
            ..SessionConfig::oracle()
        }),
        Err(DbError::TypeMismatch(_))
    ));
}

#[test]
fn database_and_prepared_handles_are_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Database>();
    assert_send_sync::<MemoryTemplate>();
    assert_send_sync::<Prepared>();
}

fn seed_people(session: &mut trixdb::Session) {
    session
        .execute(
            "CREATE TABLE ppl (id NUMBER PRIMARY KEY, name VARCHAR2(20), note VARCHAR2(20))",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO ppl VALUES (1, 'Ada', 'a')", &[])
        .unwrap();
    session
        .execute("INSERT INTO ppl VALUES (2, 'Grace', NULL)", &[])
        .unwrap();
    session
        .execute("INSERT INTO ppl VALUES (3, 'Linus', NULL)", &[])
        .unwrap();
    session.commit().unwrap();
}

#[test]
fn bind_metadata_preserves_exact_kinds_and_typed_null_domains() {
    let db = Database::builder().in_memory().unwrap();
    let mut session = db.session().unwrap();
    seed_people(&mut session);

    let repeated = session.prepare("SELECT :x + :x + :x FROM DUAL").unwrap();
    assert_eq!(repeated.describe().parameters.len(), 1);
    assert_eq!(repeated.describe().parameters[0].occurrences, 3);
    assert!(matches!(
        repeated.describe().parameters[0].kind,
        BindKind::Named { .. }
    ));
    let sum: i64 = query_scalar(&mut session, &repeated, params![7_i64]).unwrap();
    assert_eq!(sum, 21);
    let wrong_arity: Result<i64, DbError> =
        query_scalar(&mut session, &repeated, params![7_i64, 8_i64]);
    assert!(wrong_arity.is_err());

    let positional = session.prepare("SELECT ? + ? FROM DUAL").unwrap();
    assert_eq!(positional.describe().parameters.len(), 2);
    assert!(
        positional
            .describe()
            .parameters
            .iter()
            .all(|meta| meta.kind == BindKind::Positional)
    );
    let sum2: i64 = query_scalar(&mut session, &positional, params![2_i64, 3_i64]).unwrap();
    assert_eq!(sum2, 5);

    // Declared metadata survives lending/binding without midnight inference.
    let midnight = Value::Timestamp(0);
    let canonical = ValueRef::from_value(&midnight);
    assert!(matches!(
        canonical,
        ValueRef::Timestamp {
            micros: 0,
            precision: None
        }
    ));
    assert!(!matches!(canonical, ValueRef::Date(_)));

    let date_bound = Param::Value(ValueRef::date(1_700_000_000_000_000)).to_bound_param();
    assert_eq!(date_bound.data_type, Some(DataType::Date));
    let ts_bound = Param::Value(ValueRef::timestamp(123, 3)).to_bound_param();
    assert_eq!(
        ts_bound.data_type,
        Some(DataType::Timestamp { precision: 3 })
    );
    let tz_bound = Param::Value(ValueRef::timestamp_tz(123, -180, 9)).to_bound_param();
    assert_eq!(
        tz_bound.data_type,
        Some(DataType::TimestampTz { precision: 9 })
    );
    assert_eq!(
        tz_bound.value,
        Value::TimestampTz {
            utc_micros: 123,
            offset_minutes: -180
        }
    );
    let ltz_bound = Param::Value(ValueRef::timestamp_ltz(456, 6)).to_bound_param();
    assert_eq!(
        ltz_bound.data_type,
        Some(DataType::TimestampLtz { precision: 6 })
    );
    let time_bound = Param::Value(ValueRef::time(-5, 4)).to_bound_param();
    assert_eq!(time_bound.data_type, Some(DataType::Time { precision: 4 }));
    let ym_bound = Param::Value(ValueRef::interval_ym(14, 2)).to_bound_param();
    assert_eq!(
        ym_bound.data_type,
        Some(DataType::IntervalYm { precision: 2 })
    );
    let ds_bound = Param::Value(ValueRef::interval_ds(90, 4, 5)).to_bound_param();
    assert_eq!(
        ds_bound.data_type,
        Some(DataType::IntervalDs {
            day_precision: 4,
            fraction_precision: 5
        })
    );
    let unsigned_bound = Param::U64(u64::MAX).to_bound_param();
    assert_eq!(
        unsigned_bound.data_type,
        Some(DataType::Unsigned { bits: 64 })
    );
    let bool_bound = Param::Value(ValueRef::Bool(true)).to_bound_param();
    assert_eq!(bool_bound.data_type, Some(DataType::Bool));
    let bytes_bound = Param::Bytes(b"\x00\xff").to_bound_param();
    assert_eq!(bytes_bound.data_type, Some(DataType::Bytes));
    let decimal =
        Param::Value(ValueRef::Decimal(&Decimal::from(12345678901234567890u64))).to_bound_param();
    assert_eq!(
        decimal.value,
        Value::Decimal(Decimal::from(12345678901234567890u64))
    );

    let null_domain = Domain::from_data_type(&DataType::Int64).unwrap();
    let typed_null = Param::Null(null_domain.clone()).to_bound_param();
    assert!(typed_null.value.is_null());
    assert_eq!(typed_null.null_domain, Some(null_domain.clone()));

    // Typed NULL metadata is validated against the prepared descriptor.
    let by_id = session
        .prepare("SELECT name FROM ppl WHERE id = :1")
        .unwrap();
    let null_value = BoundParam::null(null_domain);
    let execution = session
        .execute_prepared_bound(&by_id, &[null_value])
        .unwrap();
    let trixdb::Outcome::Rows(cursor) = execution.outcome else {
        panic!("expected rows")
    };
    assert!(cursor.into_rows().unwrap().is_empty());

    let wrong = vec![BoundParam::value(Value::Bool(true)).with_data_type(DataType::Bool)];
    assert!(session.execute_prepared_bound(&by_id, &wrong).is_err());

    let bound = params_bound![42_i64];
    let _guard: Vec<OwnedBind> = params![42_i64];
    assert_eq!(bound[0].data_type, Some(DataType::Int64));
}

#[test]
fn query_helpers_distinguish_cardinality_and_absent_from_null() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    seed_people(&mut session);

    let row = query_one(
        &mut session,
        "SELECT name FROM ppl WHERE id = :1",
        params![1_i64],
    )
    .unwrap();
    let name: String = row.get("name").unwrap();
    assert_eq!(name, "Ada");

    assert!(
        query_one(
            &mut session,
            "SELECT name FROM ppl WHERE id = :1",
            params![99_i64]
        )
        .is_err()
    );
    assert!(query_one(&mut session, "SELECT id FROM ppl", params!()).is_err());
    assert!(query_optional(&mut session, "SELECT id FROM ppl", params!()).is_err());

    let absent = query_optional(
        &mut session,
        "SELECT name FROM ppl WHERE id = :1",
        params![99_i64],
    )
    .unwrap();
    assert!(absent.is_none());
    let present_null = query_optional(
        &mut session,
        "SELECT name FROM ppl WHERE id = :1",
        params![2_i64],
    )
    .unwrap()
    .expect("row 2 exists");
    let note: Option<String> = present_null.get("name").unwrap();
    assert_eq!(note.as_deref(), Some("Grace"));

    let absent_scalar: Option<i64> = query_optional_scalar(
        &mut session,
        "SELECT id FROM ppl WHERE id = :1",
        params![99_i64],
    )
    .unwrap();
    assert!(absent_scalar.is_none());
    let null_note: Option<Option<String>> = query_optional_scalar(
        &mut session,
        "SELECT note FROM ppl WHERE id = :1",
        params![2_i64],
    )
    .unwrap();
    assert!(
        matches!(null_note, Some(None)),
        "present NULL row differs from absence"
    );

    let zero_scalar: Result<i64, DbError> = query_scalar(
        &mut session,
        "SELECT id FROM ppl WHERE id = :1",
        params![99_i64],
    );
    assert!(zero_scalar.is_err());
    let wide_scalar: Result<i64, DbError> = query_scalar(
        &mut session,
        "SELECT id, name FROM ppl WHERE id = :1",
        params![1_i64],
    );
    assert!(wide_scalar.is_err());
    let wide_optional: Result<Option<i64>, DbError> = query_optional_scalar(
        &mut session,
        "SELECT id, name FROM ppl WHERE id = :1",
        params![99_i64],
    );
    assert!(wide_optional.is_err());

    // Prepared mutation handles fail row-only preflight before executing.
    let insert = session
        .prepare("INSERT INTO ppl (id, name) VALUES (?, ?)")
        .unwrap();
    let error = query_one(&mut session, &insert, params![10_i64, "nope"]).unwrap_err();
    assert!(matches!(error, DbError::Unsupported(_)));
    let count: i64 = query_scalar(&mut session, "SELECT COUNT(*) FROM ppl", params!()).unwrap();
    assert_eq!(count, 3);

    // Owned iterator and lending `next_ref` both preserve row order.
    let cursor = session
        .query("SELECT id FROM ppl ORDER BY id", &[])
        .unwrap();
    let ids: Vec<i64> = cursor
        .into_row_iter()
        .map(|row| {
            let row = row.unwrap();
            match row.values[0] {
                Value::Int64(id) => id,
                Value::Decimal(id) => id.to_i64().expect("integral id"),
                ref other => panic!("expected a number, got {other:?}"),
            }
        })
        .collect();
    assert_eq!(ids, vec![1, 2, 3]);

    let cursor = session
        .query("SELECT id FROM ppl ORDER BY id", &[])
        .unwrap();
    let mut lending = LendingCursor::new(cursor);
    let mut lent = Vec::new();
    while let Some(row) = lending.next_ref().unwrap() {
        let id: i64 = row.get("id").unwrap();
        lent.push(id);
    }
    assert_eq!(lent, vec![1, 2, 3]);
}

#[test]
fn streaming_batch_has_explicit_atomic_and_chunk_commit_modes() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session
        .execute(
            "CREATE TABLE batch_tbl (id NUMBER PRIMARY KEY, v NUMBER)",
            &[],
        )
        .unwrap();
    let insert = session
        .prepare("INSERT INTO batch_tbl (id, v) VALUES (?, ?)")
        .unwrap();

    let atomic_rows = (1..=5).map(|id| Ok::<_, DbError>(vec![Value::Int64(id), Value::Int64(id)]));
    let result = session
        .execute_many_stream(&insert, atomic_rows, BatchMode::atomic())
        .unwrap();
    assert_eq!(result.affected, 5);
    session.commit().unwrap();
    let count: i64 =
        query_scalar(&mut session, "SELECT COUNT(*) FROM batch_tbl", params!()).unwrap();
    assert_eq!(count, 5);

    // Atomic failure at a late row leaves no batch effect behind.
    let failing = vec![
        Ok(vec![Value::Int64(10), Value::Int64(1)]),
        Ok(vec![Value::Int64(11), Value::Int64(1)]),
        Ok(vec![Value::Int64(10), Value::Int64(1)]),
    ];
    let failure = session
        .execute_many_stream(&insert, failing.clone(), BatchMode::atomic())
        .unwrap_err();
    assert_eq!(failure.row, 2);
    let count: i64 =
        query_scalar(&mut session, "SELECT COUNT(*) FROM batch_tbl", params!()).unwrap();
    assert_eq!(count, 5, "atomic batch rolled back every row");

    // Chunk commits require no active transaction and report global row index.
    session.rollback().unwrap();
    let chunk = BatchMode::ChunkCommit {
        max_rows: NonZeroUsize::new(2).unwrap(),
    };
    let chunk_rows =
        (101..=105).map(|id| Ok::<_, DbError>(vec![Value::Int64(id), Value::Int64(id)]));
    let result = session
        .execute_many_stream(&insert, chunk_rows, chunk)
        .unwrap();
    assert_eq!(result.affected, 5);
    let count: i64 =
        query_scalar(&mut session, "SELECT COUNT(*) FROM batch_tbl", params!()).unwrap();
    assert_eq!(count, 10);
    session.rollback().unwrap();

    // Earlier chunks committed when a later chunk fails at global row 13.
    let late_failure = vec![
        Ok(vec![Value::Int64(20), Value::Int64(1)]),
        Ok(vec![Value::Int64(21), Value::Int64(1)]),
        Ok(vec![Value::Int64(22), Value::Int64(1)]),
        Ok(vec![Value::Int64(20), Value::Int64(1)]),
        Ok(vec![Value::Int64(24), Value::Int64(1)]),
    ];
    let failure = session
        .execute_many_stream(&insert, late_failure, chunk)
        .unwrap_err();
    assert_eq!(failure.row, 3);
    assert_eq!(failure.committed_rows, 2);
    session.rollback().unwrap();

    // An atomic batch past its buffer ceiling executes nothing.
    let oversized =
        (200..=300).map(|id| Ok::<_, DbError>(vec![Value::Int64(id), Value::Int64(id)]));
    let failure = session
        .execute_many_stream(&insert, oversized, BatchMode::Atomic { max_bytes: 128 })
        .unwrap_err();
    assert!(matches!(failure.error, DbError::ResourceExceeded(_)));
    assert_eq!(failure.committed_rows, 0);
    let count: i64 =
        query_scalar(&mut session, "SELECT COUNT(*) FROM batch_tbl", params!()).unwrap();
    assert_eq!(count, 12, "first chunk committed; failing chunk undone");

    // Chunk mode refuses to swallow unrelated active transaction work.
    session
        .execute("INSERT INTO batch_tbl VALUES (999, 0)", &[])
        .unwrap();
    let error = session
        .execute_many_stream(
            &insert,
            vec![Ok(vec![Value::Int64(30), Value::Int64(1)])],
            chunk,
        )
        .unwrap_err();
    assert!(matches!(error.error, DbError::Unsupported(_)));
    assert_eq!(error.row, 0);
    session.rollback().unwrap();
}

#[test]
fn open_cursor_keeps_its_cut_across_later_statements_and_commit() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    seed_people(&mut session);
    let mut cursor = session
        .query("SELECT id FROM ppl ORDER BY id", &[])
        .unwrap();
    assert_eq!(cursor.fetch(1, 4096).unwrap().len(), 1);
    session
        .execute("INSERT INTO ppl VALUES (4, 'Barbara', NULL)", &[])
        .unwrap();
    session.commit().unwrap();
    assert_eq!(cursor.into_rows().unwrap().len(), 2);
}

#[test]
fn shutdown_refuses_every_way_of_opening_a_session() {
    let db = Database::in_memory().unwrap();
    db.ensure_bootstrap_admin("ADMIN", "pw_one").unwrap();
    let lease = db.authenticate("ADMIN", "pw_one").unwrap();
    let survivor = db.clone();
    db.shutdown().unwrap();
    assert!(matches!(
        survivor.login(SessionConfig {
            schema: "ADMIN".into(),
            ..SessionConfig::oracle()
        }),
        Err(DbError::Unsupported(_))
    ));
    assert!(matches!(
        survivor.session_authenticated(
            lease,
            SessionConfig {
                schema: "ADMIN".into(),
                ..SessionConfig::oracle()
            }
        ),
        Err(DbError::Unsupported(_))
    ));
    assert!(survivor.session().is_err());
}

#[test]
fn transaction_guard_accepts_an_empty_bind_literal() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session.execute("CREATE TABLE g (id NUMBER)", &[]).unwrap();
    let mut tx = trixdb::TransactionGuard::begin(&mut session).unwrap();
    tx.execute("INSERT INTO g VALUES (1)", &[]).unwrap();
    tx.rollback().unwrap();
    let count: i64 = query_scalar(&mut session, "SELECT COUNT(*) FROM g", &[]).unwrap();
    assert_eq!(count, 0);
}

#[test]
fn streaming_cursor_outlives_its_session_and_database() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    seed_people(&mut session);
    let cursor = session
        .query("SELECT id FROM ppl ORDER BY id", &[])
        .unwrap();
    drop(session);
    drop(db);
    assert_eq!(cursor.into_rows().unwrap().len(), 3);
}

#[test]
fn declared_bind_types_named_binds_and_typed_null_macro() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session
        .execute(
            "CREATE TABLE n (id NUMBER PRIMARY KEY, ts TIMESTAMP(6), note VARCHAR2(10))",
            &[],
        )
        .unwrap();

    // INSERT and UPDATE slots are typed from the columns they meet.
    let insert = session
        .prepare("INSERT INTO n (id, ts, note) VALUES (:id, :ts, :note)")
        .unwrap();
    assert!(
        insert
            .describe()
            .parameters
            .iter()
            .all(|p| p.data_type.is_some())
    );
    let update = session
        .prepare("UPDATE n SET note = :1 WHERE id = :2")
        .unwrap();
    assert!(
        update
            .describe()
            .parameters
            .iter()
            .all(|p| p.data_type.is_some())
    );

    // Names, not positions, select the slots.
    let ordered = insert
        .describe()
        .order_named([
            ("note", BoundParam::value(Value::Varchar("a".into()))),
            (":ID", BoundParam::value(Value::Int64(1))),
            ("ts", BoundParam::value(Value::Null)),
        ])
        .unwrap();
    session.execute_prepared_bound(&insert, &ordered).unwrap();
    assert!(
        insert
            .describe()
            .order_named([("nope", BoundParam::value(Value::Int64(1)))])
            .is_err()
    );

    // A value finer than its declared type is refused, not rounded.
    let lossy = BoundParam::value(Value::Timestamp(1)).with_data_type(DataType::Date);
    let select = session.prepare("SELECT id FROM n WHERE ts = :1").unwrap();
    assert!(matches!(
        session.execute_prepared_bound(&select, &[lossy]),
        Err(DbError::TypeMismatch(_))
    ));

    // `params!` carries a typed NULL's domain.
    let domain = Domain::from_data_type(&DataType::Bytes).unwrap();
    let binds: Vec<OwnedBind> = params![Param::Null(domain.clone())];
    assert_eq!(binds[0].null_domain, Some(domain));
    assert!(session.execute_prepared_typed(&select, &binds).is_err());
}

#[test]
fn insert_ignore_counts_warnings() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session_with(SessionConfig::mysql()).unwrap();
    session
        .execute("CREATE TABLE w (id INT PRIMARY KEY)", &[])
        .unwrap();
    session.execute("INSERT INTO w VALUES (1)", &[]).unwrap();
    let execution = session
        .execute("INSERT IGNORE INTO w VALUES (1), (2)", &[])
        .unwrap();
    assert_eq!(execution.status.warning_count, 1);
    let next = session.execute("INSERT INTO w VALUES (3)", &[]).unwrap();
    assert_eq!(next.status.warning_count, 0);
}

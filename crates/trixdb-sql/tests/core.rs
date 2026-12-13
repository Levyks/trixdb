use trixdb_core::Value;
use trixdb_sql::{Execution, Engine, prepared::Outcome as Outcome, SessionConfig};

async fn row_values(result: Execution) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("expected rows")
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn affected(result: Execution) -> u64 {
    let Outcome::Mutation(m) = result.outcome else {
        panic!("expected affected")
    };
    m.affected
}

fn engine_session() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let session = engine.session(SessionConfig::oracle());
    (engine, session)
}

#[tokio::test]
async fn create_insert_select() {
    let (_engine, mut session) = engine_session();
    session
        .execute(
            "CREATE TABLE users (id NUMBER PRIMARY KEY, name VARCHAR2(50) NOT NULL)",
            &[],
        )
        .await
        .unwrap();
    let r = session
        .execute("INSERT INTO users (id, name) VALUES (1, 'alice')", &[])
        .await
        .unwrap();
    assert!(matches!(r.outcome, Outcome::Mutation(m) if m.affected == 1 as u64));
    let rows = row_values(
        session
            .execute("SELECT id, name FROM users", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        rows,
        vec![vec![Value::Int64(1), Value::Varchar("alice".into())]]
    );
}

#[tokio::test]
async fn where_order_limit_aggregates() {
    let (_engine, mut session) = engine_session();
    session
        .execute(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER, s VARCHAR2(20))",
            &[],
        )
        .await
        .unwrap();
    for i in 1..=5 {
        session
            .execute(
                &format!("INSERT INTO t VALUES ({i}, {}, 'x{i}')", i * 10),
                &[],
            )
            .await
            .unwrap();
    }
    let rows = row_values(
        session
            .execute(
                "SELECT id, v FROM t WHERE id >= 2 ORDER BY v DESC FETCH FIRST 2 ROWS ONLY",
                &[],
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        rows,
        vec![
            vec![Value::Int64(5), Value::Int64(50)],
            vec![Value::Int64(4), Value::Int64(40)]
        ]
    );
    let rows = row_values(
        session
            .execute(
                "SELECT COUNT(*), SUM(v), MIN(id), MAX(id), AVG(v) FROM t",
                &[],
            )
            .await
            .unwrap(),
    )
    .await;
    println!("agg {rows:?}");
    let rows = row_values(
        session
            .execute(
                "SELECT v, COUNT(*) FROM t GROUP BY v HAVING COUNT(*) = 1 ORDER BY v",
                &[],
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(rows.len(), 5);
}

#[tokio::test]
async fn update_delete_constraints_defaults() {
    let (_engine, mut session) = engine_session();
    session.execute("CREATE TABLE d (id INTEGER PRIMARY KEY, a VARCHAR2(10) DEFAULT 'x' NOT NULL, b INTEGER DEFAULT 7)", &[]).await.unwrap();
    assert_eq!(
        affected(
            session
                .execute("INSERT INTO d (id) VALUES (1)", &[])
                .await
                .unwrap()
        ),
        1
    );
    assert_eq!(
        row_values(session.execute("SELECT a,b FROM d", &[]).await.unwrap()).await,
        vec![vec![Value::Varchar("x".into()), Value::Int64(7)]]
    );
    assert_eq!(
        affected(
            session
                .execute("UPDATE d SET a='y', b=b+1 WHERE id=1", &[])
                .await
                .unwrap()
        ),
        1
    );
    assert_eq!(
        row_values(session.execute("SELECT a,b FROM d", &[]).await.unwrap()).await,
        vec![vec![Value::Varchar("y".into()), Value::Int64(8)]]
    );
    assert_eq!(
        affected(
            session
                .execute("DELETE FROM d WHERE id=1", &[])
                .await
                .unwrap()
        ),
        1
    );
    assert!(
        row_values(session.execute("SELECT * FROM d", &[]).await.unwrap())
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn unique_index_and_hidden_rowid() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE u (a VARCHAR2(10) UNIQUE, b INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO u VALUES ('x',1)", &[])
        .await
        .unwrap();
    let err = session
        .execute("INSERT INTO u VALUES ('x',2)", &[])
        .await
        .unwrap_err();
    println!("unique err {err}");
    let rows = row_values(
        session
            .execute("SELECT _rowid, a FROM u", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(rows[0][1], Value::Varchar("x".into()));
}

#[tokio::test]
async fn dual_virtual_join_rownum() {
    let (_engine, mut session) = engine_session();
    let rows = row_values(session.execute("SELECT 1, X FROM DUAL", &[]).await.unwrap()).await;
    println!("dual rows {rows:?}");
    assert_eq!(rows.len(), 1);
    session
        .execute(
            "CREATE TABLE a (id INTEGER PRIMARY KEY, x VARCHAR2(5))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "CREATE TABLE b (id INTEGER PRIMARY KEY, y VARCHAR2(5))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("INSERT INTO a VALUES (1,'a')", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO b VALUES (1,'b')", &[])
        .await
        .unwrap();
    let rows = row_values(
        session
            .execute("SELECT x,y FROM a JOIN b ON a.id=b.id", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        rows,
        vec![vec![Value::Varchar("a".into()), Value::Varchar("b".into())]]
    );
    let rows = row_values(
        session
            .execute("SELECT COUNT(*) FROM USER_TABLES", &[])
            .await
            .unwrap(),
    )
    .await;
    println!("user tables {rows:?}");
    let rows = row_values(
        session
            .execute("SELECT id FROM a WHERE ROWNUM <= 1", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(rows.len(), 1);
}

#[tokio::test]
async fn hash_join_composite_keys_residuals_duplicates_and_nulls() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE hj_l (a INTEGER, b INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE hj_r (a INTEGER, b INTEGER, c INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO hj_l VALUES (1,10),(1,11),(2,20),(NULL,99)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO hj_r VALUES (1,10,100),(1,10,101),(1,11,102),(3,3,300),(NULL,NULL,999)",
            &[],
        )
        .await
        .unwrap();

    let rows = row_values(session.execute(
        "SELECT l.a, l.b, r.c FROM hj_l l JOIN hj_r r ON l.a = r.a AND l.b = r.b AND r.c > 100 ORDER BY l.b, r.c",
        &[],
    ).await.unwrap()).await;
    assert_eq!(
        rows,
        vec![
            vec![Value::Int64(1), Value::Int64(10), Value::Int64(101)],
            vec![Value::Int64(1), Value::Int64(11), Value::Int64(102)],
        ]
    );

    let rows = row_values(session.execute(
        "SELECT l.b, r.c FROM hj_l l LEFT JOIN hj_r r ON l.a = r.a AND l.b = r.b ORDER BY l.b",
        &[],
    ).await.unwrap()).await;
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0], vec![Value::Int64(10), Value::Int64(100)]);
    assert_eq!(rows[1], vec![Value::Int64(10), Value::Int64(101)]);
    assert_eq!(rows[2], vec![Value::Int64(11), Value::Int64(102)]);
    assert_eq!(rows[3], vec![Value::Int64(20), Value::Null]);
    assert_eq!(rows[4], vec![Value::Int64(99), Value::Null]);

    let rows = row_values(
        session
            .execute(
                "SELECT l.b, r.c FROM hj_l l RIGHT JOIN hj_r r ON l.a = r.a AND l.b = r.b",
                &[],
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        rows,
        vec![
            vec![Value::Int64(10), Value::Int64(100)],
            vec![Value::Int64(10), Value::Int64(101)],
            vec![Value::Int64(11), Value::Int64(102)],
            vec![Value::Null, Value::Int64(300)],
            vec![Value::Null, Value::Int64(999)],
        ]
    );

    let rows = row_values(
        session
            .execute(
                "SELECT l.b, r.c FROM hj_l l FULL JOIN hj_r r ON l.a = r.a AND l.b = r.b",
                &[],
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        rows,
        vec![
            vec![Value::Int64(10), Value::Int64(100)],
            vec![Value::Int64(10), Value::Int64(101)],
            vec![Value::Int64(11), Value::Int64(102)],
            vec![Value::Int64(20), Value::Null],
            vec![Value::Int64(99), Value::Null],
            vec![Value::Null, Value::Int64(300)],
            vec![Value::Null, Value::Int64(999)],
        ]
    );
}

#[tokio::test]
async fn sequences_binds_transactions() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE SEQUENCE s START WITH 10 INCREMENT BY 5", &[])
        .await
        .unwrap();
    session
        .execute(
            "CREATE TABLE q (id INTEGER PRIMARY KEY, v VARCHAR2(10))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO q VALUES (s.NEXTVAL, :1)",
            &[Value::Varchar("a".into())],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO q VALUES (s.NEXTVAL, ?)",
            &[Value::Varchar("b".into())],
        )
        .await
        .unwrap();
    let rows = row_values(
        session
            .execute("SELECT id,v FROM q ORDER BY id", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        rows,
        vec![
            vec![Value::Int64(10), Value::Varchar("a".into())],
            vec![Value::Int64(15), Value::Varchar("b".into())]
        ]
    );
    let rows = row_values(
        session
            .execute("SELECT s.CURRVAL FROM DUAL", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(rows, vec![vec![Value::Int64(15)]]);
    session.rollback().await.unwrap();
    assert!(
        row_values(session.execute("SELECT * FROM q", &[]).await.unwrap())
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn partitioned_insert_select_prune() {
    let (_engine, mut session) = engine_session();
    session.execute("CREATE TABLE events (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, msg VARCHAR2(20)) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) RETENTION (NUMTOYMINTERVAL(6, 'MONTH'))", &[]).await.unwrap();
    session
        .execute(
            "INSERT INTO events VALUES (1, TIMESTAMP '2024-01-15 00:00:00', 'a')",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO events VALUES (2, TIMESTAMP '2024-02-15 00:00:00', 'b')",
            &[],
        )
        .await
        .unwrap();
    let rows = row_values(
        session
            .execute(
                "SELECT id FROM events WHERE ts >= TIMESTAMP '2024-02-01 00:00:00'",
                &[],
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(rows, vec![vec![Value::Int64(2)]]);
    let rows = row_values(
        session
            .execute(
                "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME='EVENTS'",
                &[],
            )
            .await
            .unwrap(),
    )
    .await;
    println!("parts {rows:?}");
}

#[tokio::test]
async fn expressions_distinct_outer_join_insert_select() {
    let (_engine, mut session) = engine_session();
    session
        .execute(
            "CREATE TABLE x (id INTEGER PRIMARY KEY, v INTEGER, s VARCHAR2(30))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "CREATE TABLE y (id INTEGER PRIMARY KEY, z VARCHAR2(30))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO x VALUES (1,10,'abc'),(2,NULL,'def'),(3,30,NULL)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("INSERT INTO y VALUES (1,'one'),(4,'four')", &[])
        .await
        .unwrap();

    let rows = row_values(session.execute("SELECT CASE WHEN v IS NULL THEN 'null' ELSE 'num' END, NVL(v,0)+1, LENGTH(s), UPPER(s) FROM x WHERE id IN (1,2) ORDER BY id", &[]).await.unwrap()).await;
    assert_eq!(
        rows[0],
        vec![
            Value::Varchar("num".into()),
            Value::Int64(11),
            Value::Int64(3),
            Value::Varchar("ABC".into())
        ]
    );
    assert_eq!(rows[1][0], Value::Varchar("null".into()));

    let rows = row_values(
        session
            .execute("SELECT COUNT(DISTINCT v) FROM x", &[])
            .await
            .unwrap(),
    )
    .await;
    println!("count distinct {rows:?}");
    let rows = row_values(
        session
            .execute(
                "SELECT x.id,z FROM x LEFT JOIN y ON x.id=y.id ORDER BY x.id",
                &[],
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0][1], Value::Varchar("one".into()));
    assert_eq!(rows[1][1], Value::Null);

    if let Some(error) = session
        .execute("CREATE TABLE copy AS SELECT * FROM x WHERE id=1", &[])
        .await
        .err()
    {
        println!("ctas unsupported {error}");
    }
    session
        .execute(
            "CREATE TABLE copy (id INTEGER PRIMARY KEY, v INTEGER, s VARCHAR2(30))",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        affected(
            session
                .execute(
                    "INSERT INTO copy SELECT * FROM x WHERE id BETWEEN 1 AND 2",
                    &[]
                )
                .await
                .unwrap()
        ),
        2
    );
    assert_eq!(
        row_values(
            session
                .execute("SELECT COUNT(*) FROM copy", &[])
                .await
                .unwrap()
        )
        .await[0][0],
        Value::Int64(2)
    );

    let rows = row_values(
        session
            .execute("SELECT DISTINCT s FROM x WHERE s IS NOT NULL", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(rows.len(), 2);
}

#[tokio::test]
async fn ddl_if_not_exists_drop_quoted_and_types() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE t (id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE IF NOT EXISTS t (id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    let err = session
        .execute("CREATE TABLE t (id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap_err();
    println!("exists err {err}");
    session
        .execute("CREATE INDEX idx_t_id ON t(id DESC)", &[])
        .await
        .unwrap();
    session.execute("DROP INDEX idx_t_id", &[]).await.unwrap();
    session.execute("DROP TABLE t", &[]).await.unwrap();
    assert!(session.execute("SELECT * FROM t", &[]).await.is_err());

    session.execute("CREATE TABLE \"Mixed\" (\"Id\" INTEGER PRIMARY KEY, d DATE, r RAW(16), b BLOB, f BINARY_DOUBLE, c CHAR(2))", &[]).await.unwrap();
    session
        .execute(
            "INSERT INTO \"Mixed\" VALUES (1, DATE '2024-01-02', 'aa', 'bb', 1.5, 'x')",
            &[],
        )
        .await
        .unwrap();
    let rows = row_values(
        session
            .execute("SELECT * FROM \"Mixed\"", &[])
            .await
            .unwrap(),
    )
    .await;
    println!("typed rows {rows:?}");
    assert_eq!(rows.len(), 1);
    assert!(session.execute("SELECT * FROM mixed", &[]).await.is_err());
}

#[tokio::test]
async fn mysql_mode_limit_and_empty_string() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("CREATE TABLE m (id INT PRIMARY KEY, s VARCHAR(10))", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO m VALUES (1, ''),(2,'x')", &[])
        .await
        .unwrap();
    let rows = row_values(
        session
            .execute("SELECT s FROM m WHERE id=1", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(rows[0][0], Value::Varchar(String::new()));
    let rows = row_values(
        session
            .execute("SELECT id FROM m ORDER BY id DESC LIMIT 1", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(rows, vec![vec![Value::Int64(2)]]);
}

#[tokio::test]
async fn composite_pk_and_secondary_index_paths() {
    let (_engine, mut session) = engine_session();
    session
        .execute(
            "CREATE TABLE ck (a INTEGER, b VARCHAR2(10), c INTEGER, PRIMARY KEY (a,b))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX ck_c ON ck(c)", &[])
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO ck VALUES (1,'x',10),(1,'y',20),(2,'x',30)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        row_values(
            session
                .execute("SELECT c FROM ck WHERE a=1 AND b='y'", &[])
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(20)]]
    );
    assert_eq!(
        row_values(
            session
                .execute("SELECT b FROM ck WHERE a=1 ORDER BY b", &[])
                .await
                .unwrap()
        )
        .await
        .len(),
        2
    );
    assert_eq!(
        row_values(
            session
                .execute("SELECT a,b FROM ck WHERE c=30", &[])
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(2), Value::Varchar("x".into())]]
    );
    assert!(
        session
            .execute("INSERT INTO ck VALUES (1,'x',99)", &[])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn transaction_rollback_commit_and_autocommit() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE tx (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO tx VALUES (1,1)", &[])
        .await
        .unwrap();
    session.rollback().await.unwrap();
    assert_eq!(
        row_values(
            session
                .execute("SELECT COUNT(*) FROM tx", &[])
                .await
                .unwrap()
        )
        .await[0][0],
        Value::Int64(0)
    );
    session
        .execute("INSERT INTO tx VALUES (1,1)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    assert_eq!(
        row_values(
            session
                .execute("SELECT COUNT(*) FROM tx", &[])
                .await
                .unwrap()
        )
        .await[0][0],
        Value::Int64(1)
    );

    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute("CREATE TABLE am (id INT PRIMARY KEY)", &[])
        .await
        .unwrap();
    mysql
        .execute("INSERT INTO am VALUES (1)", &[])
        .await
        .unwrap();
    mysql.rollback().await.unwrap();
    assert_eq!(
        row_values(mysql.execute("SELECT COUNT(*) FROM am", &[]).await.unwrap()).await[0][0],
        Value::Int64(1)
    );
}

#[tokio::test]
async fn sequence_bounds_cycle_and_drop() {
    let (_engine, mut session) = engine_session();
    session
        .execute(
            "CREATE SEQUENCE cyc START WITH 1 INCREMENT BY 2 MAXVALUE 3 CYCLE",
            &[],
        )
        .await
        .unwrap();
    for expected in [1, 3, 1] {
        assert_eq!(
            row_values(
                session
                    .execute("SELECT cyc.NEXTVAL FROM DUAL", &[])
                    .await
                    .unwrap()
            )
            .await[0][0],
            Value::Int64(expected)
        );
    }
    session
        .execute(
            "CREATE SEQUENCE nc START WITH 3 INCREMENT BY 2 MAXVALUE 3 NOCYCLE",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        row_values(
            session
                .execute("SELECT nc.NEXTVAL FROM DUAL", &[])
                .await
                .unwrap()
        )
        .await[0][0],
        Value::Int64(3)
    );
    assert!(
        session
            .execute("SELECT nc.NEXTVAL FROM DUAL", &[])
            .await
            .is_err()
    );
    session.execute("DROP SEQUENCE nc", &[]).await.unwrap();
    assert!(
        session
            .execute("SELECT nc.NEXTVAL FROM DUAL", &[])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn create_select_replace_and_drop_view() {
    let (_engine, mut session) = engine_session();
    session
        .execute(
            "CREATE TABLE view_users (id NUMBER PRIMARY KEY, name VARCHAR2(50), age NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO view_users VALUES (1, 'Ada', 36), (2, 'Young', 12), (3, 'Grace', 85)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "CREATE VIEW adult_users AS SELECT id, name FROM view_users WHERE age >= 18",
            &[],
        )
        .await
        .unwrap();

    let rows = row_values(
        session
            .execute("SELECT id, name FROM adult_users ORDER BY id", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        rows,
        vec![
            vec![Value::Int64(1), Value::Varchar("Ada".into())],
            vec![Value::Int64(3), Value::Varchar("Grace".into())]
        ]
    );

    let rows = row_values(
        session
            .execute("SELECT v.name FROM adult_users v WHERE v.id = 1", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(rows, vec![vec![Value::Varchar("Ada".into())]]);

    session
        .execute(
            "CREATE OR REPLACE VIEW adult_users (user_id, display_name) AS \
             SELECT id, name FROM view_users WHERE age >= 30",
            &[],
        )
        .await
        .unwrap();
    let result = session
        .execute(
            "SELECT user_id, display_name FROM adult_users ORDER BY user_id",
            &[],
        )
        .await
        .unwrap();
    let Outcome::Rows(rows_result) = result.outcome else {
        panic!("expected rows")
    };
    assert_eq!(rows_result.schema()[0].name, "USER_ID");
    assert_eq!(rows_result.schema()[1].name, "DISPLAY_NAME");
    let mut rows_result = rows_result;
    let mut rows = Vec::new();
    while let Some(row) = rows_result.next_row().unwrap() {
        rows.push(row.values);
    }
    assert_eq!(
        rows,
        vec![
            vec![Value::Int64(1), Value::Varchar("Ada".into())],
            vec![Value::Int64(3), Value::Varchar("Grace".into())]
        ]
    );

    session.execute("DROP VIEW adult_users", &[]).await.unwrap();
    assert!(matches!(
        session.execute("SELECT * FROM adult_users", &[]).await,
        Err(trixdb_core::DbError::TableNotFound(_))
    ));
}

#[tokio::test]
async fn nested_views_cycles_conflicts_and_dml_errors() {
    let (_engine, mut session) = engine_session();
    session
        .execute(
            "CREATE TABLE cycle_base (id NUMBER PRIMARY KEY, v NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("INSERT INTO cycle_base VALUES (1, 10), (2, 20)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE VIEW va AS SELECT id, v FROM cycle_base", &[])
        .await
        .unwrap();
    session
        .execute("CREATE VIEW vb AS SELECT id, v FROM va WHERE v >= 10", &[])
        .await
        .unwrap();
    assert_eq!(
        row_values(
            session
                .execute("SELECT v FROM vb WHERE id = 2", &[])
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(20)]]
    );

    assert!(matches!(
        session
            .execute("CREATE OR REPLACE VIEW va AS SELECT id, v FROM vb", &[])
            .await,
        Err(trixdb_core::DbError::InvalidObject(_))
    ));
    // Failed replacement is statement-atomic: the original view still works.
    assert_eq!(
        row_values(
            session
                .execute("SELECT v FROM va WHERE id = 1", &[])
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(10)]]
    );

    assert!(matches!(
        session
            .execute("CREATE TABLE va (id NUMBER PRIMARY KEY)", &[])
            .await,
        Err(trixdb_core::DbError::TableAlreadyExists(_))
    ));
    assert!(matches!(
        session.execute("INSERT INTO vb VALUES (1, 10)", &[]).await,
        Err(trixdb_core::DbError::Unsupported(_))
    ));
    assert!(matches!(
        session.execute("UPDATE vb SET v = 1", &[]).await,
        Err(trixdb_core::DbError::Unsupported(_))
    ));
    assert!(matches!(
        session.execute("DELETE FROM vb", &[]).await,
        Err(trixdb_core::DbError::Unsupported(_))
    ));
}

#[tokio::test]
async fn view_dictionary_and_invalidation() {
    let (_engine, mut session) = engine_session();
    session
        .execute(
            "CREATE TABLE dict_base (id NUMBER PRIMARY KEY, label VARCHAR2(20))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "CREATE VIEW dict_view (renamed_id, renamed_label) AS SELECT id, label FROM dict_base",
            &[],
        )
        .await
        .unwrap();

    let rows = row_values(
        session
            .execute(
                "SELECT VIEW_NAME FROM USER_VIEWS WHERE VIEW_NAME = 'DICT_VIEW'",
                &[],
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(rows, vec![vec![Value::Varchar("DICT_VIEW".into())]]);
    let rows = row_values(
        session
            .execute(
                "SELECT COLUMN_NAME FROM USER_TAB_COLUMNS WHERE TABLE_NAME = 'DICT_VIEW' ORDER BY COLUMN_ID",
                &[],
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        rows,
        vec![
            vec![Value::Varchar("RENAMED_ID".into())],
            vec![Value::Varchar("RENAMED_LABEL".into())]
        ]
    );

    session.execute("DROP TABLE dict_base", &[]).await.unwrap();
    assert!(matches!(
        session.execute("SELECT * FROM dict_view", &[]).await,
        Err(trixdb_core::DbError::InvalidObject(_))
    ));
    session
        .execute(
            "CREATE TABLE dict_base (id VARCHAR2(20) PRIMARY KEY, label VARCHAR2(20))",
            &[],
        )
        .await
        .unwrap();
    assert!(matches!(
        session.execute("SELECT * FROM dict_view", &[]).await,
        Err(trixdb_core::DbError::InvalidObject(_))
    ));
}

#[tokio::test]
async fn duplicate_view_columns_and_column_count_are_rejected() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE shape_base (a NUMBER, b NUMBER)", &[])
        .await
        .unwrap();
    assert!(matches!(
        session
            .execute(
                "CREATE VIEW bad_shape AS SELECT a AS x, b AS x FROM shape_base",
                &[]
            )
            .await,
        Err(trixdb_core::DbError::Constraint(_))
    ));
    assert!(matches!(
        session
            .execute(
                "CREATE VIEW bad_shape (only_one) AS SELECT a, b FROM shape_base",
                &[]
            )
            .await,
        Err(trixdb_core::DbError::TypeMismatch(_))
    ));
}

#[tokio::test]
async fn stored_view_sql_reparses_oracle_literals() {
    let (_engine, mut session) = engine_session();
    session
        .execute(
            "CREATE TABLE literal_base (id NUMBER PRIMARY KEY, ts TIMESTAMP, label VARCHAR2(30))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO literal_base VALUES \
             (1, TIMESTAMP '2023-12-31 23:59:59', 'before'), \
             (2, TIMESTAMP '2024-02-29 13:14:15', 'it''s after')",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "CREATE VIEW literal_view AS SELECT id, label FROM literal_base \
             WHERE ts >= TIMESTAMP '2024-01-01 00:00:00' AND label IS NOT NULL",
            &[],
        )
        .await
        .unwrap();
    let rows = row_values(
        session
            .execute("SELECT id, label FROM literal_view", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        rows,
        vec![vec![Value::Int64(2), Value::Varchar("it's after".into())]]
    );
}

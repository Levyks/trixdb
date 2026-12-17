//! JSON, UUID, unsigned, ENUM, MySQL upserts and `WITH LOCAL TIME ZONE`.

#[allow(unused_imports)]
use trixdb_core::{DbError, Value};
use trixdb_sql::{Engine, Outcome, Session, SessionConfig};

fn mysql() -> Session {
    Engine::in_memory().unwrap().session(SessionConfig::mysql())
}

fn run(s: &mut Session, sql: &str) -> u64 {
    match s
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        .outcome
    {
        Outcome::Mutation(m) => m.affected,
        _ => 0,
    }
}

fn fail(s: &mut Session, sql: &str) -> DbError {
    match s.execute(sql, &[]) {
        Ok(_) => panic!("{sql} succeeded"),
        Err(e) => e,
    }
}

/// Every row as `a|b|c`.
fn rows(s: &mut Session, sql: &str) -> Vec<String> {
    let Outcome::Rows(cursor) = s
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        .outcome
    else {
        panic!("expected rows for {sql}");
    };
    cursor
        .into_rows()
        .unwrap()
        .iter()
        .map(|row| {
            row.values
                .iter()
                .map(|v| match v {
                    Value::Null => "NULL".into(),
                    Value::Varchar(s) => s.clone(),
                    Value::Uuid(id) => trixdb_core::Uuid::from_bytes(*id).to_string(),
                    Value::Int64(v) => v.to_string(),
                    Value::Decimal(v) => v.to_string(),
                    Value::Bool(v) => v.to_string(),
                    Value::Timestamp(v) => trixdb_core::datetime::timestamp_to_string(*v),
                    other => format!("{other:?}"),
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

#[test]
fn mysql_json_paths_and_operators() {
    let mut s = mysql();
    run(&mut s, "CREATE TABLE j (id INT PRIMARY KEY, doc JSON)");
    run(
        &mut s,
        r#"INSERT INTO j VALUES (1, '{"a": {"b": [1, "x"]}, "n": 2}')"#,
    );
    assert_eq!(
        rows(&mut s, "SELECT doc->'$.a' FROM j"),
        [r#"{"b": [1, "x"]}"#]
    );
    assert_eq!(rows(&mut s, "SELECT doc->>'$.a.b[1]' FROM j"), ["x"]);
    assert_eq!(rows(&mut s, "SELECT doc->'$.a.b[1]' FROM j"), [r#""x""#]);
    assert_eq!(
        rows(&mut s, "SELECT JSON_EXTRACT(doc, '$.n', '$.a.b[0]') FROM j"),
        ["[2, 1]"]
    );
    assert_eq!(
        rows(&mut s, "SELECT JSON_EXTRACT(doc, '$.zz') FROM j"),
        ["NULL"]
    );
    assert_eq!(
        rows(&mut s, "SELECT id FROM j WHERE doc->>'$.n' = 2"),
        ["1"]
    );
    assert!(s.execute("INSERT INTO j VALUES (2, '{bad')", &[]).is_err());
}

#[test]
fn oracle_json_value_query_exists() {
    let mut s = Engine::in_memory()
        .unwrap()
        .session(SessionConfig::oracle());
    run(&mut s, "CREATE TABLE j (id NUMBER PRIMARY KEY, doc JSON)");
    run(
        &mut s,
        r#"INSERT INTO j VALUES (1, '{"name":"Ada","tags":["a","b"],"age":36}')"#,
    );
    assert_eq!(
        rows(&mut s, "SELECT JSON_VALUE(doc, '$.name') FROM j"),
        ["Ada"]
    );
    assert_eq!(
        rows(&mut s, "SELECT JSON_VALUE(doc, '$.tags') FROM j"),
        ["NULL"]
    );
    assert_eq!(
        rows(&mut s, "SELECT JSON_QUERY(doc, '$.tags') FROM j"),
        [r#"["a","b"]"#]
    );
    assert_eq!(
        rows(&mut s, "SELECT id FROM j WHERE JSON_EXISTS(doc, '$.age')"),
        ["1"]
    );
    assert!(rows(&mut s, "SELECT id FROM j WHERE JSON_EXISTS(doc, '$.zz')").is_empty());
}

#[test]
fn uuid_unsigned_and_enum_columns() {
    let mut s = mysql();
    run(
        &mut s,
        "CREATE TABLE t (id UUID PRIMARY KEY, n INT UNSIGNED, b BIGINT UNSIGNED, \
                 c ENUM('small','medium','large'))",
    );
    run(
        &mut s,
        "INSERT INTO t VALUES ('6CCD780C-BABA-1026-9564-5B8C656024DB', 4294967295, \
                 18446744073709551615, 'LARGE')",
    );
    run(
        &mut s,
        "INSERT INTO t VALUES ('00000000000000000000000000000001', 0, 1, 'medium')",
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT * FROM t WHERE id = '6CCD780C-BABA-1026-9564-5B8C656024DB'"
        ),
        ["6ccd780c-baba-1026-9564-5b8c656024db|4294967295|18446744073709551615|large"]
    );
    assert_eq!(
        rows(&mut s, "SELECT c FROM t ORDER BY c"),
        ["medium", "large"]
    );
    assert_eq!(
        rows(&mut s, "SELECT c FROM t ORDER BY c DESC"),
        ["large", "medium"]
    );
    for bad in [
        "INSERT INTO t VALUES ('00000000000000000000000000000002', -1, 0, 'small')",
        "INSERT INTO t VALUES ('00000000000000000000000000000002', 4294967296, 0, 'small')",
        "INSERT INTO t VALUES ('00000000000000000000000000000002', 0, 0, 'huge')",
        "INSERT INTO t VALUES ('nope', 0, 0, 'small')",
    ] {
        fail(&mut s, bad);
    }
    assert_eq!(rows(&mut s, "SHOW COLUMNS FROM t").len(), 4);
}

#[test]
fn native_uuid_generation_and_strict_vendor_mode() {
    use trixdb_core::Uuid;

    for (mut config, from) in [
        (SessionConfig::mysql(), ""),
        (SessionConfig::oracle(), " FROM dual"),
    ] {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(config.clone());
        let Outcome::Rows(cursor) = s
            .execute(
                &format!("SELECT UUID_V4(), UUID_V7(), UUID_V7(){from}"),
                &[],
            )
            .unwrap()
            .outcome
        else {
            panic!("expected UUID results");
        };
        let result = cursor.into_rows().unwrap();
        let [Value::Uuid(v4), Value::Uuid(v7), Value::Uuid(next)] = result[0].values.as_slice()
        else {
            panic!("expected native UUID values");
        };
        assert_eq!(Uuid::from_bytes(*v4).get_version_num(), 4);
        assert_eq!(Uuid::from_bytes(*v7).get_version_num(), 7);
        assert_eq!(v4[8] & 0xc0, 0x80);
        assert_eq!(v7[8] & 0xc0, 0x80);
        assert!(v7 < next);
        fail(&mut s, &format!("SELECT UUID_V4(1){from}"));

        config.strict_vendor = true;
        let mut s = engine.session(config);
        fail(&mut s, "CREATE TABLE t (id UUID)");
        fail(&mut s, &format!("SELECT CAST(NULL AS UUID){from}"));
        fail(&mut s, &format!("SELECT UUID_V7(){from}"));
        run(&mut s, "CREATE TABLE t (id INT)");
        fail(&mut s, "ALTER TABLE t ADD extra UUID");
    }
}

#[cfg(feature = "redb")]
#[test]
fn native_uuid_indexes_and_rows_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("uuid.redb");
    {
        let mut s = Engine::open(&path).unwrap().session(SessionConfig::mysql());
        run(
            &mut s,
            "CREATE TABLE u (id UUID PRIMARY KEY, alt UUID NOT NULL)",
        );
        run(&mut s, "CREATE UNIQUE INDEX ux ON u (alt DESC)");
        run(
            &mut s,
            "INSERT INTO u VALUES \
             ('ffffffff-ffff-ffff-ffff-ffffffffffff','00000000-0000-0000-0000-000000000001'),\
             ('00000000-0000-0000-0000-000000000000','00000000-0000-0000-0000-000000000002')",
        );
        fail(
            &mut s,
            "INSERT INTO u VALUES \
             ('00000000-0000-0000-0000-000000000003','00000000-0000-0000-0000-000000000002')",
        );
        fail(
            &mut s,
            "INSERT INTO u VALUES \
             ('-00000000000000000000000000000003','00000000-0000-0000-0000-000000000003')",
        );
        assert_eq!(
            rows(&mut s, "SELECT alt FROM u ORDER BY alt"),
            [
                "00000000-0000-0000-0000-000000000001",
                "00000000-0000-0000-0000-000000000002"
            ],
        );
        assert_eq!(
            rows(
                &mut s,
                "SELECT alt FROM u WHERE alt = '00000000000000000000000000000002'"
            ),
            ["00000000-0000-0000-0000-000000000002"],
        );
    }
    let mut s = Engine::open(&path).unwrap().session(SessionConfig::mysql());
    assert_eq!(
        rows(&mut s, "SELECT id FROM u ORDER BY id"),
        [
            "00000000-0000-0000-0000-000000000000",
            "ffffffff-ffff-ffff-ffff-ffffffffffff"
        ],
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT alt FROM u WHERE alt = '00000000000000000000000000000002'"
        ),
        ["00000000-0000-0000-0000-000000000002"],
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT id FROM u WHERE id = 'FFFFFFFF-FFFF-FFFF-FFFF-FFFFFFFFFFFF'"
        ),
        ["ffffffff-ffff-ffff-ffff-ffffffffffff"],
    );
}

#[test]
fn auto_increment_and_last_insert_id() {
    let mut s = mysql();
    run(
        &mut s,
        "CREATE TABLE a (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10))",
    );
    run(&mut s, "INSERT INTO a (v) VALUES ('x'), ('y')");
    assert_eq!(rows(&mut s, "SELECT LAST_INSERT_ID()"), ["1"]);
    run(&mut s, "INSERT INTO a VALUES (10, 'z')");
    assert_eq!(rows(&mut s, "SELECT LAST_INSERT_ID()"), ["1"]);
    run(&mut s, "INSERT INTO a VALUES (NULL, 'n'), (0, 'o')");
    assert_eq!(rows(&mut s, "SELECT LAST_INSERT_ID()"), ["11"]);
    assert_eq!(
        rows(&mut s, "SELECT id, v FROM a ORDER BY id"),
        ["1|x", "2|y", "10|z", "11|n", "12|o"]
    );
}

#[test]
fn on_duplicate_key_update_and_replace() {
    let mut s = mysql();
    run(
        &mut s,
        "CREATE TABLE k (id INT AUTO_INCREMENT PRIMARY KEY, \
                 email VARCHAR(30) UNIQUE, hits INT)",
    );
    run(
        &mut s,
        "INSERT INTO k (email, hits) VALUES ('a', 1), ('b', 1)",
    );
    let upsert = "INSERT INTO k (email, hits) VALUES ('a', 5), ('c', 7) \
                  ON DUPLICATE KEY UPDATE hits = hits + VALUES(hits)";
    assert_eq!(run(&mut s, upsert), 3);
    assert_eq!(
        run(
            &mut s,
            "INSERT INTO k VALUES (1, 'a', 6) ON DUPLICATE KEY UPDATE hits = hits"
        ),
        0
    );
    assert_eq!(
        rows(&mut s, "SELECT email, hits FROM k ORDER BY email"),
        ["a|6", "b|1", "c|7"]
    );
    // One row in the way of the primary key, another of the unique key.
    assert_eq!(run(&mut s, "REPLACE INTO k VALUES (1, 'b', 9)"), 3);
    assert_eq!(
        rows(&mut s, "SELECT id, email, hits FROM k WHERE email = 'b'"),
        ["1|b|9"]
    );
    assert_eq!(rows(&mut s, "SELECT COUNT(*) FROM k"), ["2"]);
    assert_eq!(run(&mut s, "INSERT IGNORE INTO k VALUES (1, 'zz', 0)"), 0);
    // An update that would collide with another unique key still fails.
    let error = fail(
        &mut s,
        "INSERT INTO k VALUES (1, 'q', 0) ON DUPLICATE KEY UPDATE email = 'c'",
    );
    assert!(matches!(error, DbError::UniqueViolation(_)), "{error:?}");
    let mut oracle = Engine::in_memory()
        .unwrap()
        .session(SessionConfig::oracle());
    run(&mut oracle, "CREATE TABLE k (id NUMBER PRIMARY KEY)");
    fail(&mut oracle, "REPLACE INTO k VALUES (1)");
}

#[test]
fn timestamp_with_local_time_zone_follows_the_session() {
    let engine = Engine::in_memory().unwrap();
    let mut east = engine.session(SessionConfig::oracle());
    run(&mut east, "ALTER SESSION SET TIME_ZONE = '+03:00'");
    run(
        &mut east,
        "CREATE TABLE z (id NUMBER PRIMARY KEY, at TIMESTAMP(3) WITH LOCAL TIME ZONE)",
    );
    run(
        &mut east,
        "INSERT INTO z VALUES (1, TIMESTAMP '2024-05-01 12:00:00')",
    );
    run(&mut east, "COMMIT");
    let mut utc = engine.session(SessionConfig::oracle());
    assert_eq!(rows(&mut utc, "SELECT at FROM z"), ["2024-05-01 09:00:00"]);
    assert_eq!(
        rows(&mut east, "SELECT * FROM z"),
        ["1|2024-05-01 12:00:00"]
    );
    assert_eq!(
        rows(
            &mut east,
            "SELECT id FROM z WHERE at = TIMESTAMP '2024-05-01 12:00:00'"
        ),
        ["1"]
    );
    run(&mut east, "UPDATE z SET at = at + INTERVAL '1' HOUR");
    run(&mut east, "COMMIT");
    utc.commit().unwrap();
    assert_eq!(
        rows(&mut utc, "SELECT t.at FROM z t"),
        ["2024-05-01 10:00:00"]
    );
    assert_eq!(
        rows(
            &mut utc,
            "SELECT data_type FROM user_tab_columns WHERE table_name = 'Z' AND column_name = 'AT'"
        ),
        ["TIMESTAMP(3) WITH LOCAL TIME ZONE"]
    );
}

use trixdb_sql::EngineExt as _;

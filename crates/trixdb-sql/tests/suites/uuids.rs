//! The `UUID` type over keys, joins, constraints and binds, and the strict
//! vendor mode that hides it. A UUID orders by its sixteen bytes, which is the
//! order of its canonical text.

use trixdb_core::{DbError, Uuid, Value};
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn rows(session: &mut Session, sql: &str, binds: &[Value]) -> Vec<Vec<Value>> {
    match session
        .execute(sql, binds)
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .outcome
    {
        Outcome::Rows(cursor) => cursor
            .into_rows()
            .unwrap()
            .into_iter()
            .map(|row| row.values)
            .collect(),
        other => panic!("{sql}: {other:?}"),
    }
}

/// The failure of `sql`, whether it opens or only fails on a row.
#[track_caller]
fn refused(session: &mut Session, sql: &str, binds: &[Value]) -> DbError {
    session
        .execute(sql, binds)
        .and_then(|execution| match execution.outcome {
            Outcome::Rows(cursor) => cursor.into_rows().map(drop),
            _ => Ok(()),
        })
        .err()
        .unwrap_or_else(|| panic!("accepted: {sql} {binds:?}"))
}

fn id(high: u8, low: u8) -> [u8; 16] {
    let mut bytes = [0; 16];
    (bytes[0], bytes[15]) = (high, low);
    bytes
}

fn text(bytes: [u8; 16]) -> Value {
    Value::Varchar(Uuid::from_bytes(bytes).to_string())
}

fn dialects() -> [(SessionConfig, &'static str, &'static str); 2] {
    [
        (SessionConfig::mysql(), "INT", "BINARY(16)"),
        (SessionConfig::oracle(), "NUMBER", "RAW(16)"),
    ]
}

#[test]
fn uuids_order_by_their_bytes_on_every_access_path() {
    // First and last bytes on both sides of the sign bit: neither a signed nor
    // a little-endian comparison passes.
    let mut ids = Vec::new();
    for high in [0x00, 0x7f, 0x80, 0xff] {
        for low in [0x00, 0x7f, 0x80, 0xff] {
            ids.push(id(high, low));
        }
    }
    for (config, int, _) in dialects() {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(config);
        run(
            &mut s,
            &format!("CREATE TABLE t (id UUID PRIMARY KEY, alt UUID, n {int})"),
        );
        run(&mut s, "CREATE INDEX t_alt ON t (alt DESC)");
        let insert = s.prepare("INSERT INTO t VALUES (?, ?, ?)").unwrap();
        // Scattered, so insertion order is not the answer.
        for step in 0..ids.len() {
            let at = step * 7 % ids.len();
            let value = Value::Uuid(ids[at]);
            s.execute_prepared(&insert, &[value.clone(), value, Value::Int64(at as i64)])
                .unwrap();
        }
        let column = |values: &[[u8; 16]]| -> Vec<Vec<Value>> {
            values.iter().map(|id| vec![Value::Uuid(*id)]).collect()
        };
        let reversed: Vec<_> = ids.iter().rev().copied().collect();
        for (sql, expected) in [
            ("SELECT id FROM t ORDER BY id", &ids),
            ("SELECT id FROM t ORDER BY id DESC", &reversed),
            (
                "SELECT alt FROM t WHERE alt IS NOT NULL ORDER BY alt DESC",
                &reversed,
            ),
            // An expression no index answers sorts by value.
            ("SELECT MAX(id) AS m FROM t GROUP BY n ORDER BY m", &ids),
        ] {
            assert_eq!(rows(&mut s, sql, &[]), column(expected), "{sql}");
        }
        for key in ["id", "alt"] {
            let sql = format!("SELECT {key} FROM t WHERE {key} > ? AND {key} <= ? ORDER BY {key}");
            for bind in [Value::Uuid as fn([u8; 16]) -> Value, text] {
                assert_eq!(
                    rows(&mut s, &sql, &[bind(ids[5]), bind(ids[9])]),
                    column(&ids[6..=9]),
                    "{sql}"
                );
            }
        }
        let extremes = rows(&mut s, "SELECT MIN(id), MAX(alt) FROM t", &[]);
        assert_eq!(extremes, [[Value::Uuid(ids[0]), Value::Uuid(ids[15])]]);
    }
}

#[test]
fn uuid_keys_are_unique_and_referenced_whatever_their_spelling() {
    for (config, int, _) in dialects() {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(config);
        run(
            &mut s,
            &format!("CREATE TABLE p (id UUID PRIMARY KEY, n {int}, u UUID UNIQUE)"),
        );
        run(
            &mut s,
            &format!(
                "CREATE TABLE c (k {int} PRIMARY KEY, pid UUID, \
                 FOREIGN KEY (pid) REFERENCES p (id))"
            ),
        );
        let key = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
        run(&mut s, &format!("INSERT INTO p VALUES ('{key}', 1, NULL)"));
        // NULLs never collide in a unique key.
        run(&mut s, "INSERT INTO p VALUES (UUID_V4(), 2, NULL)");
        for same in [
            key.to_uppercase(),
            key.replace('-', ""),
            format!("{{{key}}}"),
        ] {
            let error = refused(
                &mut s,
                &format!("INSERT INTO p VALUES ('{same}', 9, NULL)"),
                &[],
            );
            assert!(
                matches!(error, DbError::UniqueViolation { .. }),
                "{same}: {error:?}"
            );
        }
        let native = Value::Uuid(Uuid::parse_str(key).unwrap().into_bytes());
        s.execute("INSERT INTO c VALUES (1, ?)", std::slice::from_ref(&native))
            .unwrap();
        s.execute(
            "INSERT INTO c VALUES (2, ?)",
            &[Value::Varchar(key.to_uppercase())],
        )
        .unwrap();
        run(&mut s, "INSERT INTO c VALUES (3, NULL)");
        let missing = [Value::Uuid(id(1, 1))];
        assert!(matches!(
            refused(&mut s, "INSERT INTO c VALUES (4, ?)", &missing),
            DbError::ForeignKeyParentMissing { .. }
        ));
        refused(&mut s, &format!("DELETE FROM p WHERE id = '{key}'"), &[]);
        for join in [
            "SELECT c.k FROM c JOIN p ON p.id = c.pid ORDER BY c.k",
            "SELECT c.k FROM c WHERE c.pid IN (SELECT id FROM p) ORDER BY c.k",
            "SELECT c.k FROM c WHERE EXISTS (SELECT 1 FROM p WHERE p.id = c.pid) ORDER BY c.k",
        ] {
            let found: Vec<_> = rows(&mut s, join, &[])
                .into_iter()
                .map(|row| row[0].as_i64_lossless().unwrap())
                .collect();
            assert_eq!(found, [1, 2], "{join}");
        }
        let grouped = rows(
            &mut s,
            "SELECT pid, COUNT(*) FROM c WHERE pid = ? GROUP BY pid",
            std::slice::from_ref(&native),
        );
        assert_eq!(grouped[0][0], native);
        assert_eq!(grouped[0][1].as_i64_lossless(), Some(2));
    }
}

#[test]
fn malformed_uuids_are_refused_before_anything_is_stored() {
    for (config, int, _) in dialects() {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(config);
        run(&mut s, &format!("CREATE TABLE t (id UUID, n {int})"));
        for bad in [
            Value::Varchar("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a1".into()),
            Value::Varchar("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a111".into()),
            Value::Varchar("g0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11".into()),
            Value::Varchar("a0eebc999c0b-4ef8-bb6d-6bb9bd380a11".into()),
            Value::Bytes(vec![0; 15]),
            Value::Bytes(vec![0; 17]),
            Value::Int64(1),
            Value::Bool(true),
        ] {
            refused(&mut s, "INSERT INTO t VALUES (?, 1)", &[bad]);
        }
        assert!(rows(&mut s, "SELECT id FROM t", &[]).is_empty());
        // Sixteen bytes are a UUID; NULL stays NULL.
        s.execute(
            "INSERT INTO t VALUES (?, 1)",
            &[Value::Bytes(id(9, 9).to_vec())],
        )
        .unwrap();
        s.execute("INSERT INTO t VALUES (?, 2)", &[Value::Null])
            .unwrap();
        assert_eq!(
            rows(&mut s, "SELECT id FROM t ORDER BY n", &[]),
            [[Value::Uuid(id(9, 9))], [Value::Null]]
        );
    }
}

/// `BINARY(16)` and `RAW(16)` are what applications use where the vendor has
/// no UUID type. They stay bytes.
#[test]
fn native_uuids_bind_to_the_vendor_binary_columns() {
    for (config, int, binary) in dialects() {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(config);
        run(
            &mut s,
            &format!("CREATE TABLE b (id {binary} PRIMARY KEY, n {int})"),
        );
        for (n, high) in [(1, 0x80), (2, 0x7f)] {
            let binds = [Value::Uuid(id(high, 1)), Value::Int64(n)];
            s.execute("INSERT INTO b VALUES (?, ?)", &binds).unwrap();
        }
        assert_eq!(
            rows(&mut s, "SELECT id FROM b ORDER BY id", &[]),
            [
                [Value::Bytes(id(0x7f, 1).to_vec())],
                [Value::Bytes(id(0x80, 1).to_vec())]
            ]
        );
        for bind in [Value::Uuid(id(0x7f, 1)), Value::Bytes(id(0x7f, 1).to_vec())] {
            let found = rows(&mut s, "SELECT n FROM b WHERE id = ?", &[bind]);
            assert_eq!(found[0][0].as_i64_lossless(), Some(2));
        }
        // The same key in a UUID column joins with the bytes.
        run(&mut s, "CREATE TABLE u (id UUID PRIMARY KEY)");
        s.execute("INSERT INTO u VALUES (?)", &[Value::Uuid(id(0x7f, 1))])
            .unwrap();
        let joined = rows(&mut s, "SELECT b.n FROM b JOIN u ON u.id = b.id", &[]);
        assert_eq!(joined.len(), 1);
        assert_eq!(joined[0][0].as_i64_lossless(), Some(2));
    }
}

/// The vendors' own generators keep their types, next to the extensions.
#[test]
fn generators_have_their_documented_version_and_type() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    let row = rows(&mut mysql, "SELECT UUID(), UUID_TO_BIN(UUID())", &[]).remove(0);
    let Value::Varchar(own) = &row[0] else {
        panic!("MySQL's UUID() is text: {row:?}");
    };
    let own = Uuid::parse_str(own).unwrap();
    assert_eq!(own.get_version_num(), 1);
    assert_eq!(own.as_bytes()[10] & 1, 1, "a random node is multicast");
    assert!(matches!(&row[1], Value::Bytes(bytes) if bytes.len() == 16));
    let mut oracle = engine.session(SessionConfig::oracle());
    let row = rows(&mut oracle, "SELECT SYS_GUID() FROM dual", &[]).remove(0);
    assert!(
        matches!(&row[0], Value::Bytes(bytes) if bytes.len() == 16),
        "{row:?}"
    );

    for (config, int, _) in dialects() {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(config);
        run(
            &mut s,
            &format!(
                "CREATE TABLE d (n {int} PRIMARY KEY, \
                 v4 UUID DEFAULT (UUID_V4()) NOT NULL, v7 UUID DEFAULT (UUID_V7()) NOT NULL)"
            ),
        );
        let insert = s.prepare("INSERT INTO d (n) VALUES (?)").unwrap();
        for n in 0..50 {
            s.execute_prepared(&insert, &[Value::Int64(n)]).unwrap();
        }
        let generated = rows(&mut s, "SELECT v4, v7 FROM d ORDER BY n", &[]);
        let mut last = [0; 16];
        let mut seen = std::collections::HashSet::new();
        for row in generated {
            let (Value::Uuid(v4), Value::Uuid(v7)) = (&row[0], &row[1]) else {
                panic!("{row:?}");
            };
            assert_eq!(Uuid::from_bytes(*v4).get_version_num(), 4);
            assert_eq!(Uuid::from_bytes(*v7).get_version_num(), 7);
            assert!(*v7 > last, "version 7 keys grow with insertion");
            last = *v7;
            assert!(seen.insert(*v4), "a reused default repeated its value");
        }
    }
}

#[test]
fn strict_sessions_hide_the_extension_at_every_depth() {
    for (config, int, _) in dialects() {
        let oracle = config.dialect == trixdb_core::Dialect::Oracle;
        let engine = Engine::in_memory().unwrap();
        let mut open = engine.session(config.clone());
        let mut strict = engine.session(SessionConfig {
            strict_vendor: true,
            ..config
        });
        run(
            &mut open,
            &format!("CREATE TABLE t (id {int} PRIMARY KEY, n {int})"),
        );
        run(&mut open, "INSERT INTO t VALUES (1, 1)");
        let mut texts = vec![
            "SELECT (SELECT UUID_V4() FROM t) FROM t".to_string(),
            "SELECT n FROM t WHERE EXISTS (SELECT 1 FROM t i WHERE UUID_V7() IS NOT NULL AND i.id = t.id)".into(),
            "SELECT * FROM (SELECT UUID_V4() AS g FROM t) d".into(),
            "WITH w AS (SELECT CAST(NULL AS UUID) AS g FROM t) SELECT g FROM w".into(),
            "SELECT 1 FROM t UNION ALL SELECT CASE WHEN UUID_V4() IS NULL THEN 1 ELSE 2 END FROM t".into(),
            "INSERT INTO t SELECT 5, CASE WHEN UUID_V4() IS NULL THEN 1 END FROM t WHERE 1 = 0".into(),
            "UPDATE t SET n = CASE WHEN UUID_V7() IS NULL THEN 0 ELSE 1 END".into(),
            "DELETE FROM t WHERE id = 99 AND UUID_V4() IS NULL".into(),
        ];
        if oracle {
            texts.extend([
                "DECLARE v VARCHAR2(64); BEGIN SELECT UUID_V4() INTO v FROM dual; END;".into(),
                "DECLARE v VARCHAR2(64); BEGIN v := UUID_V4(); END;".into(),
                "BEGIN EXECUTE IMMEDIATE 'UPDATE t SET n = 1 WHERE UUID_V4() IS NULL'; END;".into(),
            ]);
        }
        for sql in &texts {
            // The open session first: what it compiled must not serve the
            // strict one, nor a refusal the open one.
            for _ in 0..2 {
                run(&mut open, sql);
                refused(&mut strict, sql, &[]);
                let prepared = strict
                    .prepare(sql)
                    .and_then(|statement| strict.execute_prepared(&statement, &[]).map(drop));
                assert!(prepared.is_err(), "{sql}");
            }
        }
        for ddl in [
            "CREATE VIEW sv AS SELECT UUID_V4() AS g FROM t".to_string(),
            format!("CREATE TABLE s1 (id {int} DEFAULT (CASE WHEN UUID_V4() IS NULL THEN 1 END))"),
            format!("CREATE TABLE s2 (id {int}, CHECK (UUID_V4() IS NOT NULL))"),
            "CREATE TABLE s3 AS SELECT CAST(NULL AS UUID) AS g FROM t".into(),
        ] {
            refused(&mut strict, &ddl, &[]);
        }
        for missing in ["sv", "s1", "s2", "s3"] {
            refused(&mut open, &format!("SELECT * FROM {missing}"), &[]);
        }

        refused(
            &mut strict,
            "ALTER TABLE t MODIFY n INT DEFAULT (CASE WHEN UUID_V4() IS NULL THEN 1 END)",
            &[],
        );
        if oracle {
            // A function keeps the language of the session that defined it.
            let function = |name: &str, body: &str| {
                format!(
                    "CREATE FUNCTION {name} RETURN VARCHAR2 IS v VARCHAR2(64); \
                     BEGIN {body} RETURN v; END;"
                )
            };
            for (name, body) in [
                ("f", "SELECT UUID_V4() INTO v FROM dual;"),
                ("g", "v := UUID_V4();"),
                (
                    "h",
                    "EXECUTE IMMEDIATE 'SELECT UUID_V4() FROM dual' INTO v;",
                ),
            ] {
                run(&mut open, &function(name, body));
                let call = format!("SELECT {name}() FROM dual");
                assert_eq!(rows(&mut open, &call, &[]).len(), 1);
                assert_eq!(rows(&mut strict, &call, &[]).len(), 1);
                run(&mut open, &format!("DROP FUNCTION {name}"));
                // Written by a strict session it is either refused or of no use.
                if strict.execute(&function(name, body), &[]).is_ok() {
                    refused(&mut strict, &call, &[]);
                    run(&mut strict, &format!("DROP FUNCTION {name}"));
                }
            }
        }

        // An object defined by an open session keeps its own language: a strict
        // one reads and writes it without naming the extension.
        run(
            &mut open,
            &format!("CREATE TABLE o (n {int} PRIMARY KEY, g UUID DEFAULT (UUID_V7()))"),
        );
        run(
            &mut open,
            "CREATE VIEW ov AS SELECT n, UUID_V4() AS g FROM o",
        );
        run(&mut strict, "INSERT INTO o (n) VALUES (1)");
        assert!(matches!(
            rows(&mut strict, "SELECT g FROM o", &[])[0][0],
            Value::Uuid(_)
        ));
        assert_eq!(rows(&mut strict, "SELECT g FROM ov", &[]).len(), 1);
        strict.reset().unwrap();
        refused(&mut strict, &texts[0], &[]);
    }
}

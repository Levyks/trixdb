//! Cross-dialect system relation verification (architecture invariant 5):
//! objects created through one dialect are inspected through the other,
//! representations are individually correct, and dictionary names do not
//! leak across dialects.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::{Engine, Outcome, SessionConfig};

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut cursor) = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .outcome
    else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = cursor.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn varchar(value: &Value) -> &str {
    match value {
        Value::Varchar(s) => s.as_str(),
        other => panic!("expected varchar, got {other:?}"),
    }
}

#[test]
fn mysql_table_comments_are_visible_in_information_schema() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE commented(id INT) COMMENT='migration history'",
        "CREATE TABLE plain(id INT)",
        "CREATE VIEW visible AS SELECT id FROM plain",
    ] {
        mysql.execute(sql, &[]).unwrap();
    }
    mysql.commit().unwrap();
    let result = rows(
        &mut mysql,
        "SELECT TABLE_NAME, TABLE_COMMENT FROM information_schema.TABLES \
         WHERE TABLE_NAME IN ('commented', 'plain', 'visible') ORDER BY TABLE_NAME",
    );
    assert_eq!(result.len(), 3);
    assert_eq!(varchar(&result[0][1]), "migration history");
    assert_eq!(varchar(&result[1][1]), "");
    assert_eq!(varchar(&result[2][1]), "VIEW");
}

#[test]
fn mysql_keywords_report_reserved_and_nonreserved_words() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    let result = rows(
        &mut mysql,
        "SELECT WORD, RESERVED FROM information_schema.KEYWORDS \
         WHERE WORD IN ('SELECT', 'ACTION', 'WINDOW', 'NOT_A_MYSQL_KEYWORD') ORDER BY WORD",
    );
    assert_eq!(result.len(), 3);
    assert_eq!(varchar(&result[0][0]), "ACTION");
    assert_eq!(result[0][1], Value::Int64(0));
    assert_eq!(varchar(&result[1][0]), "SELECT");
    assert_eq!(result[1][1], Value::Int64(1));
    assert_eq!(varchar(&result[2][0]), "WINDOW");
    assert_eq!(result[2][1], Value::Int64(1));
}

#[test]
fn mysql_named_locks_belong_to_connections() {
    let engine = Engine::in_memory().unwrap();
    let mut a = engine.session(SessionConfig::mysql());
    let mut b = engine.session(SessionConfig::mysql());
    let scalar =
        |session: &mut trixdb_sql::Session, sql: &str| rows(session, sql).remove(0).remove(0);
    assert_eq!(
        scalar(&mut a, "SELECT GET_LOCK('Flyway', 0)"),
        Value::Int64(1)
    );
    assert_eq!(
        scalar(&mut a, "SELECT GET_LOCK('flyway', 0)"),
        Value::Int64(1)
    );
    a.commit().unwrap();
    assert_eq!(
        scalar(&mut b, "SELECT GET_LOCK('FLYWAY', 0)"),
        Value::Int64(0)
    );
    assert_eq!(
        scalar(&mut b, "SELECT RELEASE_LOCK('flyway')"),
        Value::Int64(0)
    );
    assert_eq!(
        scalar(&mut a, "SELECT RELEASE_LOCK('flyway')"),
        Value::Int64(1)
    );
    assert_eq!(
        scalar(&mut b, "SELECT IS_FREE_LOCK('flyway')"),
        Value::Int64(0)
    );
    a.reset().unwrap();
    assert_eq!(
        scalar(&mut b, "SELECT IS_FREE_LOCK('flyway')"),
        Value::Int64(1)
    );
    assert_eq!(
        scalar(&mut b, "SELECT GET_LOCK('flyway', 0)"),
        Value::Int64(1)
    );
    drop(b);
    assert_eq!(
        scalar(&mut a, "SELECT IS_FREE_LOCK('flyway')"),
        Value::Int64(1)
    );
    assert_eq!(scalar(&mut a, "SELECT RELEASE_LOCK('flyway')"), Value::Null);
    match a.execute("SELECT GET_LOCK('', 0)", &[]) {
        Err(_) => {}
        Ok(execution) => {
            let Outcome::Rows(mut cursor) = execution.outcome else {
                panic!("expected a query result");
            };
            assert!(cursor.next_row().is_err());
        }
    }
}

#[test]
fn information_schema_reports_mysql_created_objects_with_declared_spelling() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute(
            "CREATE TABLE mytab(id INTEGER PRIMARY KEY, label VARCHAR(40) NOT NULL)",
            &[],
        )
        .unwrap();
    mysql.commit().unwrap();

    // TABLES: declared spelling, BASE TABLE type, engine name.
    let result = rows(
        &mut mysql,
        "SELECT TABLE_NAME, TABLE_TYPE, ENGINE FROM information_schema.TABLES WHERE TABLE_NAME = 'mytab'",
    );
    assert_eq!(result.len(), 1, "one row for mytab: {result:?}");
    assert_eq!(varchar(&result[0][0]), "mytab");
    assert_eq!(varchar(&result[0][1]), "BASE TABLE");
    assert_eq!(varchar(&result[0][2]), "InnoDB");

    // COLUMNS: ordinal positions, nullability, mysql type names.
    let result = rows(
        &mut mysql,
        "SELECT COLUMN_NAME, ORDINAL_POSITION, IS_NULLABLE, DATA_TYPE, COLUMN_KEY \
         FROM information_schema.COLUMNS WHERE TABLE_NAME = 'mytab' ORDER BY ORDINAL_POSITION",
    );
    assert_eq!(result.len(), 2);
    assert_eq!(varchar(&result[0][0]), "id");
    assert_eq!(result[0][1], Value::Int64(1));
    assert_eq!(varchar(&result[0][2]), "NO");
    // Reference (MariaDB 11.8.10 and MySQL 8.4.13, G02 probe): INTEGER reports `int`.
    assert_eq!(varchar(&result[0][3]), "int");
    assert_eq!(varchar(&result[0][4]), "PRI");
    assert_eq!(varchar(&result[1][0]), "label");
    assert_eq!(varchar(&result[1][2]), "NO");
    assert_eq!(varchar(&result[1][3]), "varchar");

    // SCHEMATA includes the session namespace.
    let result = rows(
        &mut mysql,
        "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA",
    );
    assert!(!result.is_empty(), "schemata non-empty");

    // TABLE_CONSTRAINTS / KEY_COLUMN_USAGE / STATISTICS reflect the PK.
    let result = rows(
        &mut mysql,
        "SELECT CONSTRAINT_NAME, CONSTRAINT_TYPE FROM information_schema.TABLE_CONSTRAINTS WHERE TABLE_NAME = 'mytab'",
    );
    assert_eq!(result.len(), 1);
    assert_eq!(varchar(&result[0][0]), "PRIMARY");
    assert_eq!(varchar(&result[0][1]), "PRIMARY KEY");

    let result = rows(
        &mut mysql,
        "SELECT COLUMN_NAME, ORDINAL_POSITION FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_NAME = 'mytab'",
    );
    assert_eq!(result.len(), 1);
    assert_eq!(varchar(&result[0][0]), "id");

    let result = rows(
        &mut mysql,
        "SELECT INDEX_NAME, COLUMN_NAME, NON_UNIQUE FROM information_schema.STATISTICS WHERE TABLE_NAME = 'mytab'",
    );
    assert_eq!(result.len(), 1);
    assert_eq!(varchar(&result[0][0]), "PRIMARY");
    assert_eq!(varchar(&result[0][1]), "id");
    assert_eq!(result[0][2], Value::Int64(0));
}

#[test]
fn cross_dialect_same_object_identity_visible() {
    let engine = Engine::in_memory().unwrap();
    // Create through Oracle; inspect through MySQL and vice versa Ã¢â‚¬â€ the same
    // underlying objects, two correct representations.
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute(
            "CREATE TABLE shared_items(id INTEGER PRIMARY KEY, v INTEGER)",
            &[],
        )
        .unwrap();
    oracle
        .execute("INSERT INTO shared_items VALUES (1, 10)", &[])
        .unwrap();
    oracle.commit().unwrap();

    // Oracle representation: canonical uppercase, USER_TABLES shape.
    let result = rows(&mut oracle, "SELECT TABLE_NAME FROM USER_TABLES");
    assert!(
        result.iter().any(|r| varchar(&r[0]) == "SHARED_ITEMS"),
        "oracle sees SHARED_ITEMS uppercase: {result:?}"
    );

    // MySQL representation of the same object: information_schema row for
    // the same underlying table. The declared spelling was lowercase in the
    // Oracle DDL text, but Oracle's folding means the declared identity of
    // an unquoted Oracle object IS uppercase Ã¢â‚¬â€ the spelling capture records
    // what was written, and information_schema displays it. Either way the
    // object identity is one: data inserted through Oracle reads in MySQL.
    let mut mysql = engine.session(SessionConfig::mysql());
    let result = rows(
        &mut mysql,
        "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_TYPE = 'BASE TABLE'",
    );
    assert!(
        result
            .iter()
            .any(|r| varchar(&r[0]).eq_ignore_ascii_case("shared_items")),
        "mysql sees the same table: {result:?}"
    );
    let result = rows(&mut mysql, "SELECT id, v FROM shared_items");
    assert_eq!(result, vec![vec![Value::Int64(1), Value::Int64(10)]]);

    // Snapshot isolation is real: the Oracle session's open transaction
    // reads its own pinned catalog cut, so cross-session DDL committed
    // afterwards is visible only in a new transaction. This is correctness,
    // not a propagation failure.
    oracle.commit().unwrap();

    // And reverse: create in MySQL, read in Oracle.
    mysql
        .execute("CREATE TABLE reverse_items(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    mysql
        .execute("INSERT INTO reverse_items VALUES (7)", &[])
        .unwrap();
    mysql.commit().unwrap();
    let result = rows(&mut oracle, "SELECT id FROM reverse_items");
    assert_eq!(result, vec![vec![Value::Int64(7)]]);
    // Oracle dictionary reports it under Oracle naming rules.
    let result = rows(&mut oracle, "SELECT TABLE_NAME FROM USER_TABLES");
    assert!(
        result.iter().any(|r| varchar(&r[0]) == "REVERSE_ITEMS"),
        "oracle dictionary shows the mysql-created table canonicalized: {result:?}"
    );
}

#[test]
fn dictionary_names_do_not_leak_across_dialects() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    let mut mysql = engine.session(SessionConfig::mysql());

    // Oracle names must not resolve in MySQL sessions.
    for sql in [
        "SELECT * FROM USER_TABLES",
        "SELECT * FROM ALL_OBJECTS",
        "SELECT * FROM SYS.ALL_TABLES",
        "SELECT * FROM DUAL",
    ] {
        assert!(
            mysql.execute(sql, &[]).is_err(),
            "{sql} must not resolve in MySQL mode"
        );
    }
    // information_schema must not resolve in Oracle sessions.
    for sql in [
        "SELECT * FROM information_schema.TABLES",
        "SELECT * FROM information_schema.SCHEMATA",
    ] {
        assert!(
            oracle.execute(sql, &[]).is_err(),
            "{sql} must not resolve in Oracle mode"
        );
    }
    // Unqualified TABLES in MySQL is a user table reference, never the
    // dictionary Ã¢â‚¬â€ must fail as a missing table.
    assert!(
        mysql.execute("SELECT * FROM TABLES", &[]).is_err(),
        "unqualified TABLES is not the dictionary in MySQL"
    );
}

#[test]
fn ddl_propagates_to_both_representations() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute("CREATE TABLE evolving(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    mysql.commit().unwrap();

    let count = rows(
        &mut mysql,
        "SELECT COUNT(*) FROM information_schema.COLUMNS WHERE TABLE_NAME = 'evolving'",
    );
    assert_eq!(count[0][0], Value::Int64(1));

    // NOTE: ALTER TABLE ADD COLUMN is not implemented in the engine for any
    // dialect (tracked engine capability gap, recorded in the oracle review
    // ledger) Ã¢â‚¬â€ ALTER-based propagation verifies when the capability exists.
    // The propagation proof here uses CREATE INDEX (a constraint-relevant
    // metadata change) and DROP below.
    mysql
        .execute("CREATE UNIQUE INDEX evolving_id_uq ON evolving(id)", &[])
        .unwrap();
    mysql.commit().unwrap();
    let count = rows(
        &mut mysql,
        "SELECT COUNT(*) FROM information_schema.STATISTICS WHERE TABLE_NAME = 'evolving'",
    );
    assert_eq!(
        count[0][0],
        Value::Int64(2),
        "index creation propagates to STATISTICS"
    );
    let count = rows(
        &mut mysql,
        "SELECT COUNT(*) FROM information_schema.TABLE_CONSTRAINTS WHERE TABLE_NAME = 'evolving'",
    );
    // MySQL reports unique indexes in TABLE_CONSTRAINTS. Oracle's
    // USER_CONSTRAINTS below distinguishes a standalone index from a constraint.
    assert_eq!(
        count[0][0],
        Value::Int64(2),
        "MySQL reports both the primary key and unique index"
    );

    let mut oracle = engine.session(SessionConfig::oracle());
    let count = rows(
        &mut oracle,
        "SELECT COUNT(*) FROM USER_TAB_COLUMNS WHERE TABLE_NAME = 'EVOLVING'",
    );
    assert_eq!(
        count[0][0],
        Value::Int64(1),
        "oracle dictionary agrees on columns"
    );
    let count = rows(
        &mut oracle,
        "SELECT COUNT(*) FROM USER_CONSTRAINTS WHERE TABLE_NAME = 'EVOLVING'",
    );
    assert_eq!(
        count[0][0],
        Value::Int64(1),
        "oracle dictionary agrees: index-only unique index is not a constraint"
    );

    // DROP removes it everywhere.
    mysql.execute("DROP TABLE evolving", &[]).unwrap();
    mysql.commit().unwrap();
    let count = rows(
        &mut mysql,
        "SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_NAME = 'evolving'",
    );
    assert_eq!(count[0][0], Value::Int64(0));
    // Same snapshot-isolation rule as above: end the Oracle transaction so
    // its next read observes the post-DROP catalog cut.
    oracle.commit().unwrap();
    let count = rows(&mut oracle, "SELECT COUNT(*) FROM USER_TABLES");
    assert_eq!(count[0][0], Value::Int64(0));
}

#[test]
fn index_creation_propagates_to_statistics() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute(
            "CREATE TABLE indexed_items(id INTEGER PRIMARY KEY, v INTEGER)",
            &[],
        )
        .unwrap();
    mysql
        .execute("CREATE INDEX v_ix ON indexed_items(v)", &[])
        .unwrap();
    mysql.commit().unwrap();
    let result = rows(
        &mut mysql,
        "SELECT INDEX_NAME, COLUMN_NAME, NON_UNIQUE FROM information_schema.STATISTICS WHERE TABLE_NAME = 'indexed_items' ORDER BY INDEX_NAME",
    );
    assert_eq!(
        result.len(),
        2,
        "primary alias + secondary index: {result:?}"
    );
    assert!(
        result
            .iter()
            .any(|r| varchar(&r[0]) == "v_ix" && varchar(&r[1]) == "v"),
        "secondary index row carries declared spelling: {result:?}"
    );
}

#[test]
fn show_tables_columns_create_in_mysql_mode() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute(
            "CREATE TABLE showme(id INTEGER PRIMARY KEY, label VARCHAR(40) NOT NULL)",
            &[],
        )
        .unwrap();
    mysql.commit().unwrap();

    // SHOW TABLES: one column named Tables_in_<schema>, declared spellings.
    let result = rows(&mut mysql, "SHOW TABLES");
    assert!(
        result.iter().any(|r| varchar(&r[0]) == "showme"),
        "SHOW TABLES lists showme: {result:?}"
    );
    // LIKE filter narrows.
    let result = rows(&mut mysql, "SHOW TABLES LIKE 'show%'");
    assert_eq!(result.len(), 1);
    let result = rows(&mut mysql, "SHOW TABLES LIKE 'nomatch%'");
    assert!(result.is_empty());

    // SHOW COLUMNS: Field/Type/Null/Key/Default/Extra.
    let result = rows(&mut mysql, "SHOW COLUMNS FROM showme");
    assert_eq!(result.len(), 2, "two columns: {result:?}");
    assert_eq!(varchar(&result[0][0]), "id");
    assert_eq!(varchar(&result[0][1]), "int");
    assert_eq!(varchar(&result[0][2]), "NO");
    assert_eq!(varchar(&result[0][3]), "PRI");
    assert_eq!(varchar(&result[1][0]), "label");
    assert_eq!(varchar(&result[1][1]), "varchar(40)");

    // SHOW CREATE TABLE: executable-shaped DDL rendering.
    let result = rows(&mut mysql, "SHOW CREATE TABLE showme");
    assert_eq!(result.len(), 1);
    assert_eq!(varchar(&result[0][0]), "showme");
    let ddl = varchar(&result[0][1]);
    assert!(ddl.contains("CREATE TABLE `showme`"), "rendered ddl: {ddl}");
    assert!(ddl.contains("`id` int"), "rendered ddl: {ddl}");
    assert!(
        ddl.contains("`label` varchar(40) NOT NULL"),
        "rendered ddl: {ddl}"
    );
    assert!(ddl.contains("PRIMARY KEY (`id`)"), "rendered ddl: {ddl}");
}

#[test]
fn show_is_mysql_only() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    // SHOW is MySQL grammar; Oracle sessions must not execute it Ã¢â‚¬â€ either
    // the parse fails or the dispatch rejects. It must never silently work.
    assert!(
        oracle.execute("SHOW TABLES", &[]).is_err(),
        "SHOW TABLES must not execute in Oracle mode"
    );
}

#[test]
fn prepared_plans_do_not_leak_across_dialects() {
    let engine = Engine::in_memory().unwrap();
    // Prepare under one dialect, execute under another: the fingerprint
    // includes the dialect and rejects cross-dialect reuse.
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute("CREATE TABLE fp_items(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    oracle.commit().unwrap();
    let prepared = oracle.prepare("SELECT id FROM fp_items").unwrap();
    // Same text prepared in a MySQL session must compile independently.
    let mut mysql = engine.session(SessionConfig::mysql());
    let mysql_prepared = mysql.prepare("SELECT id FROM fp_items").unwrap();
    // The real fingerprint check: executing a handle prepared in one dialect
    // from a session of the other must fail with the dialect-mismatch error
    // rather than silently execute with wrong semantics.
    let cross = mysql.execute_prepared(&prepared, &[]);
    assert!(
        cross.is_err()
            && cross
                .unwrap_err()
                .to_string()
                .contains("different session context"),
        "cross-dialect prepared execution must be rejected"
    );
    // Both handles execute correctly in their own dialect.
    let Outcome::Rows(_) = oracle.execute_prepared(&prepared, &[]).unwrap().outcome else {
        panic!("oracle prepared executes");
    };
    let Outcome::Rows(_) = mysql
        .execute_prepared(&mysql_prepared, &[])
        .unwrap()
        .outcome
    else {
        panic!("mysql prepared executes");
    };
}

#[test]
fn memory_template_fork_preserves_metadata_and_spellings() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute(
            "CREATE TABLE forkbase(id INTEGER PRIMARY KEY, note VARCHAR(20))",
            &[],
        )
        .unwrap();
    mysql
        .execute("INSERT INTO forkbase VALUES (1, 'x')", &[])
        .unwrap();
    mysql.commit().unwrap();

    // Fork through the memory-template cut: the child sees identical
    // catalog state with spellings intact.
    let (image, pin) = engine.memory_template_cut().unwrap();
    let child_engine =
        Engine::from_template_child(image.open_storage().unwrap(), Default::default(), pin)
            .unwrap();
    let mut child = child_engine.session(SessionConfig::mysql());
    let result = rows(
        &mut child,
        "SELECT TABLE_NAME, COLUMN_NAME FROM information_schema.COLUMNS WHERE TABLE_NAME = 'forkbase' ORDER BY ORDINAL_POSITION",
    );
    assert_eq!(result.len(), 2);
    assert_eq!(varchar(&result[0][0]), "forkbase");
    assert_eq!(varchar(&result[0][1]), "id");
    assert_eq!(varchar(&result[1][1]), "note");
    // Data itself is visible.
    let result = rows(&mut child, "SELECT note FROM forkbase");
    assert_eq!(result, vec![vec![Value::Varchar("x".into())]]);
    // Oracle representation in the fork agrees.
    let mut child_oracle = child_engine.session(SessionConfig::oracle());
    let result = rows(&mut child_oracle, "SELECT TABLE_NAME FROM USER_TABLES");
    assert!(result.iter().any(|r| varchar(&r[0]) == "FORKBASE"));
}

#[test]
fn persistent_reopen_preserves_metadata_and_spellings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let engine = Engine::open(&path).unwrap();
        let mut mysql = engine.session(SessionConfig::mysql());
        mysql
            .execute(
                "CREATE TABLE persistme(id INTEGER PRIMARY KEY, tag VARCHAR(10))",
                &[],
            )
            .unwrap();
        mysql
            .execute("CREATE UNIQUE INDEX tag_uq ON persistme(tag)", &[])
            .unwrap();
        mysql.commit().unwrap();
    }
    // Reopen: catalog reload through the versioned codec must restore the
    // declared spellings exactly Ã¢â‚¬â€ the codec carries them as optional TLV
    // fields (K1.3 evolution contract).
    let engine = Engine::open(&path).unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    let result = rows(
        &mut mysql,
        "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_TYPE = 'BASE TABLE'",
    );
    assert!(
        result.iter().any(|r| varchar(&r[0]) == "persistme"),
        "spelling survives reopen: {result:?}"
    );
    let result = rows(
        &mut mysql,
        "SELECT INDEX_NAME, COLUMN_NAME FROM information_schema.STATISTICS WHERE TABLE_NAME = 'persistme' ORDER BY INDEX_NAME",
    );
    assert!(
        result
            .iter()
            .any(|r| varchar(&r[0]) == "tag_uq" && varchar(&r[1]) == "tag"),
        "index spelling survives reopen: {result:?}"
    );
    let result = rows(&mut mysql, "SHOW CREATE TABLE persistme");
    assert!(varchar(&result[0][1]).contains("CREATE TABLE `persistme`"));
}

#[test]
fn embedded_mysql_simulator_with_oracle_compatibility_views_and_mvcc() {
    use trixdb_core::DbError;

    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig {
        schema: "SIM".into(),
        ..SessionConfig::mysql()
    });

    // Embedded MySQL creates internal simulator tables, indexes, CHECK and FK constraints.
    mysql
        .execute(
            "CREATE TABLE sim_orders (\
             id BIGINT PRIMARY KEY, \
             order_no VARCHAR(32) NOT NULL, \
             amount DECIMAL(12, 2), \
             note VARCHAR(100), \
             created_at DATETIME(6) NOT NULL, \
             order_day DATE NOT NULL, \
             CONSTRAINT chk_sim_amount CHECK (amount >= 0))",
            &[],
        )
        .unwrap();
    mysql
        .execute(
            "CREATE INDEX sim_orders_day_ix ON sim_orders (order_day)",
            &[],
        )
        .unwrap();
    mysql
        .execute(
            "CREATE TABLE sim_items (\
             item_id BIGINT PRIMARY KEY, \
             order_id BIGINT NOT NULL, \
             sku VARCHAR(24) NOT NULL, \
             CONSTRAINT fk_sim_item_order FOREIGN KEY (order_id) REFERENCES sim_orders(id) ON DELETE CASCADE)",
            &[],
        )
        .unwrap();

    // Insert initial rows including empty string `""` vs SQL `NULL`.
    mysql
        .execute(
            "INSERT INTO sim_orders VALUES \
             (1, 'ORD-001', 123.45, '', '2026-06-01 10:15:30.123456', '2026-06-01'), \
             (2, 'ORD-002', NULL, NULL, '2026-06-02 08:00:00.000000', '2026-06-02')",
            &[],
        )
        .unwrap();
    mysql
        .execute(
            "INSERT INTO sim_items VALUES (10, 1, 'SKU-A'), (11, 1, 'SKU-B')",
            &[],
        )
        .unwrap();
    mysql.commit().unwrap();

    // Oracle session creates compatibility views over the MySQL tables.
    let mut oracle = engine.session(SessionConfig {
        schema: "SIM".into(),
        ..SessionConfig::oracle()
    });
    oracle
        .execute(
            "CREATE VIEW v_sim_orders AS \
             SELECT id, order_no, \
                    NVL(amount, 0) AS amount_nvl, \
                    CAST(amount AS NUMBER(12, 2)) AS amount_num, \
                    NULLIF(note, '') AS note_nullif, \
                    CASE WHEN LENGTH(note) = 0 THEN NULL ELSE note END AS note_oracled, \
                    CAST(created_at AS DATE) AS created_date, \
                    order_day \
             FROM sim_orders",
            &[],
        )
        .unwrap();
    oracle
        .execute(
            "CREATE VIEW v_sim_order_items AS \
             SELECT o.order_no, i.sku, CAST(o.amount AS NUMBER(12, 2)) AS amount \
             FROM sim_orders o JOIN sim_items i ON i.order_id = o.id",
            &[],
        )
        .unwrap();
    oracle.commit().unwrap();

    // Query Oracle compatibility views: empty string stays "" at storage (note_nullif),
    // while Oracle CASE LENGTH=0 maps "" -> NULL cleanly, and NVL/CAST work.
    let v_rows = rows(
        &mut oracle,
        "SELECT id, order_no, amount_nvl, amount_num, note_nullif, note_oracled \
         FROM v_sim_orders ORDER BY id",
    );
    assert_eq!(v_rows.len(), 2);
    assert_eq!(v_rows[0][0], Value::Int64(1));
    assert_eq!(varchar(&v_rows[0][1]), "ORD-001");
    assert_eq!(
        v_rows[0][2],
        Value::Decimal(trixdb_core::Decimal::new(12345, 2))
    );
    assert_eq!(
        v_rows[0][3],
        Value::Decimal(trixdb_core::Decimal::new(12345, 2))
    );
    assert_eq!(v_rows[0][4], Value::Varchar(String::new()));
    assert_eq!(v_rows[0][5], Value::Null);
    assert_eq!(v_rows[1][2], Value::Int64(0));
    assert_eq!(v_rows[1][3], Value::Null);

    // Oracle dictionary exposes accurate metadata for BOTH Oracle views and MySQL tables.
    let view_cols = rows(
        &mut oracle,
        "SELECT COLUMN_NAME, DATA_TYPE, DATA_PRECISION, DATA_SCALE, DATA_LENGTH \
         FROM ALL_TAB_COLUMNS WHERE OWNER = 'SIM' AND TABLE_NAME = 'V_SIM_ORDERS' \
         ORDER BY COLUMN_ID",
    );
    assert_eq!(view_cols.len(), 8);
    let amt_col = view_cols
        .iter()
        .find(|r| varchar(&r[0]) == "AMOUNT_NUM")
        .unwrap();
    assert_eq!(varchar(&amt_col[1]), "NUMBER");
    assert_eq!(amt_col[2], Value::Int64(12));
    assert_eq!(amt_col[3], Value::Int64(2));
    let dt_col = view_cols
        .iter()
        .find(|r| varchar(&r[0]) == "CREATED_DATE")
        .unwrap();
    assert_eq!(varchar(&dt_col[1]), "DATE");
    assert_eq!(dt_col[4], Value::Int64(7));
    let day_col = view_cols
        .iter()
        .find(|r| varchar(&r[0]) == "ORDER_DAY")
        .unwrap();
    assert_eq!(varchar(&day_col[1]), "DATE");
    assert_eq!(day_col[4], Value::Int64(7));

    let user_views = rows(
        &mut oracle,
        "SELECT VIEW_NAME FROM USER_VIEWS ORDER BY VIEW_NAME",
    );
    assert_eq!(
        user_views,
        vec![
            vec![Value::Varchar("V_SIM_ORDERS".into())],
            vec![Value::Varchar("V_SIM_ORDER_ITEMS".into())],
        ]
    );

    let tables = rows(
        &mut oracle,
        "SELECT TABLE_NAME FROM USER_TABLES WHERE TABLE_NAME = 'V_SIM_ORDERS'",
    );
    assert!(tables.is_empty(), "USER_TABLES must exclude views");
    let objects = rows(
        &mut oracle,
        "SELECT OBJECT_TYPE FROM USER_OBJECTS WHERE OBJECT_NAME = 'V_SIM_ORDERS' AND OBJECT_TYPE = 'VIEW'",
    );
    assert_eq!(objects, vec![vec![Value::Varchar("VIEW".into())]]);

    let all_cons = rows(
        &mut oracle,
        "SELECT TABLE_NAME, CONSTRAINT_NAME, CONSTRAINT_TYPE, DELETE_RULE \
         FROM ALL_CONSTRAINTS WHERE OWNER = 'SIM' ORDER BY TABLE_NAME, CONSTRAINT_TYPE, CONSTRAINT_NAME",
    );
    assert!(
        all_cons.iter().any(|r| {
            varchar(&r[0]) == "SIM_ORDERS"
                && varchar(&r[1]) == "CHK_SIM_AMOUNT"
                && varchar(&r[2]) == "C"
        }),
        "missing CHECK constraint in ALL_CONSTRAINTS: {all_cons:?}"
    );
    assert!(
        all_cons.iter().any(|r| {
            varchar(&r[0]) == "SIM_ITEMS"
                && varchar(&r[1]) == "FK_SIM_ITEM_ORDER"
                && varchar(&r[2]) == "R"
                && varchar(&r[3]) == "CASCADE"
        }),
        "missing FK constraint in ALL_CONSTRAINTS: {all_cons:?}"
    );

    // MySQL information_schema also exposes CHECK, FOREIGN KEY, and view columns accurately.
    let mysql_cons = rows(
        &mut mysql,
        "SELECT TABLE_NAME, CONSTRAINT_NAME, CONSTRAINT_TYPE \
         FROM information_schema.TABLE_CONSTRAINTS WHERE TABLE_SCHEMA = 'sim' \
         ORDER BY TABLE_NAME, CONSTRAINT_TYPE, CONSTRAINT_NAME",
    );
    assert!(
        mysql_cons.iter().any(|r| {
            varchar(&r[0]) == "sim_orders"
                && varchar(&r[1]) == "chk_sim_amount"
                && varchar(&r[2]) == "CHECK"
        }),
        "MySQL TABLE_CONSTRAINTS missing CHECK: {mysql_cons:?}"
    );
    assert!(
        mysql_cons.iter().any(|r| {
            varchar(&r[0]) == "sim_items"
                && varchar(&r[1]) == "fk_sim_item_order"
                && varchar(&r[2]) == "FOREIGN KEY"
        }),
        "MySQL TABLE_CONSTRAINTS missing FOREIGN KEY: {mysql_cons:?}"
    );
    let mysql_kcu = rows(
        &mut mysql,
        "SELECT COLUMN_NAME, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME \
         FROM information_schema.KEY_COLUMN_USAGE \
         WHERE TABLE_NAME = 'sim_items' AND CONSTRAINT_NAME = 'FK_SIM_ITEM_ORDER'",
    );
    assert_eq!(
        mysql_kcu,
        vec![vec![
            Value::Varchar("order_id".into()),
            Value::Varchar("sim_orders".into()),
            Value::Varchar("id".into()),
        ]]
    );
    let mysql_view_cols = rows(
        &mut mysql,
        "SELECT COLUMN_NAME, DATA_TYPE, NUMERIC_PRECISION, NUMERIC_SCALE \
         FROM information_schema.COLUMNS \
         WHERE TABLE_NAME = 'v_sim_orders' AND COLUMN_NAME = 'AMOUNT_NUM'",
    );
    assert_eq!(
        mysql_view_cols,
        vec![vec![
            Value::Varchar("AMOUNT_NUM".into()),
            Value::Varchar("decimal".into()),
            Value::Int64(12),
            Value::Int64(2),
        ]]
    );

    // Live MVCC updates/inserts committed by embedded MySQL are visible on Oracle's next snapshot.
    oracle.commit().unwrap();
    mysql
        .execute(
            "INSERT INTO sim_orders VALUES (3, 'ORD-003', 55.50, 'fresh', '2026-06-03 09:00:00', '2026-06-03')",
            &[],
        )
        .unwrap();
    mysql
        .execute("UPDATE sim_orders SET amount = 200.00 WHERE id = 1", &[])
        .unwrap();
    mysql.commit().unwrap();

    let live_oracle = rows(
        &mut oracle,
        "SELECT id, amount_num, note_oracled FROM v_sim_orders ORDER BY id",
    );
    assert_eq!(
        live_oracle,
        vec![
            vec![Value::Int64(1), Value::Int64(200), Value::Null,],
            vec![Value::Int64(2), Value::Null, Value::Null],
            vec![
                Value::Int64(3),
                Value::Decimal(trixdb_core::Decimal::new(5550, 2)),
                Value::Varchar("fresh".into()),
            ],
        ]
    );
    oracle.commit().unwrap();

    // ViewDef.creation preserves dialect even cross-dialect:
    // MySQL session queries Oracle view (NVL), and Oracle session queries MySQL view (IFNULL + '').
    mysql
        .execute(
            "CREATE VIEW v_mysql_over_orders AS \
             SELECT id, IFNULL(note, '') AS note_or_empty FROM sim_orders",
            &[],
        )
        .unwrap();
    mysql.commit().unwrap();
    let from_mysql = rows(
        &mut mysql,
        "SELECT id, amount_nvl FROM v_sim_orders WHERE id = 2",
    );
    assert_eq!(from_mysql, vec![vec![Value::Int64(2), Value::Int64(0)]]);
    let from_oracle = rows(
        &mut oracle,
        "SELECT id, note_or_empty FROM v_mysql_over_orders WHERE id = 2",
    );
    assert_eq!(
        from_oracle,
        vec![vec![Value::Int64(2), Value::Varchar(String::new())]]
    );
    oracle.commit().unwrap();

    // Privilege isolation: restricted wire user with SELECT ONLY on compatibility views
    // cannot see or query internal `sim_orders` / `sim_items` tables directly.
    oracle
        .execute("CREATE USER wire_ro IDENTIFIED BY secret", &[])
        .unwrap();
    oracle
        .execute("GRANT CREATE SESSION TO wire_ro", &[])
        .unwrap();
    oracle
        .execute("GRANT SELECT ON sim.v_sim_orders TO wire_ro", &[])
        .unwrap();
    let mut wire_ro = crate::support::login_as(
        &engine,
        "WIRE_RO",
        "secret",
        SessionConfig {
            schema: "WIRE_RO".into(),
            ..SessionConfig::oracle()
        },
    )
    .unwrap();
    let ro_rows = rows(&mut wire_ro, "SELECT COUNT(*) FROM sim.v_sim_orders");
    assert_eq!(ro_rows, vec![vec![Value::Int64(3)]]);
    assert!(matches!(
        wire_ro.execute("SELECT * FROM sim.sim_orders", &[]),
        Err(DbError::TableNotFound(_))
    ));
    let ro_all_tables = rows(&mut wire_ro, "SELECT TABLE_NAME FROM ALL_TABLES");
    assert!(
        ro_all_tables.is_empty(),
        "internal tables hidden: {ro_all_tables:?}"
    );
    let ro_all_views = rows(&mut wire_ro, "SELECT OWNER, VIEW_NAME FROM ALL_VIEWS");
    assert_eq!(
        ro_all_views,
        vec![vec![
            Value::Varchar("SIM".into()),
            Value::Varchar("V_SIM_ORDERS".into())
        ]]
    );
}

#[test]
fn mysql_information_schema_filters_by_privilege_for_restricted_user() {
    let engine = Engine::in_memory().unwrap();
    let mut owner = engine.session(SessionConfig {
        schema: "SIM".into(),
        ..SessionConfig::oracle()
    });
    owner
        .execute("CREATE TABLE secret_t (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    owner
        .execute("CREATE TABLE pub_t (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    owner
        .execute("CREATE USER bob IDENTIFIED BY secret", &[])
        .unwrap();
    owner.execute("GRANT CREATE SESSION TO bob", &[]).unwrap();
    owner
        .execute("GRANT SELECT ON sim.pub_t TO bob", &[])
        .unwrap();

    let mut bob_mysql = crate::support::login_as(
        &engine,
        "BOB",
        "secret",
        SessionConfig {
            schema: "BOB".into(),
            ..SessionConfig::mysql()
        },
    )
    .unwrap();
    let visible = rows(
        &mut bob_mysql,
        "SELECT TABLE_SCHEMA, TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA <> 'information_schema' ORDER BY TABLE_NAME",
    );
    assert_eq!(
        visible,
        // MySQL clients see namespaces in lower case (reference: schema names are case-sensitive).
        vec![vec![
            Value::Varchar("sim".into()),
            Value::Varchar("pub_t".into()),
        ]]
    );
    let visible_cols = rows(
        &mut bob_mysql,
        "SELECT TABLE_NAME, COLUMN_NAME FROM information_schema.COLUMNS",
    );
    assert_eq!(
        visible_cols,
        vec![vec![
            Value::Varchar("pub_t".into()),
            Value::Varchar("id".into()),
        ]]
    );
}

#[test]
fn show_tables_and_views_follow_principal_visibility_like_information_schema() {
    let engine = Engine::in_memory().unwrap();
    let mut owner = engine.session(SessionConfig {
        schema: "APP".into(),
        ..SessionConfig::oracle()
    });
    for sql in [
        "CREATE TABLE app.secret_t (id NUMBER PRIMARY KEY)",
        "CREATE VIEW app.secret_v AS SELECT id FROM app.secret_t",
        "CREATE TABLE app.shared_t (id NUMBER PRIMARY KEY)",
        "CREATE VIEW app.shared_v AS SELECT id FROM app.shared_t",
        "CREATE USER bob IDENTIFIED BY secret",
        "GRANT CREATE SESSION TO bob",
        "CREATE ROLE readers",
    ] {
        owner
            .execute(sql, &[])
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    owner.commit().unwrap();

    let mut bob = crate::support::login_as(
        &engine,
        "BOB",
        "secret",
        SessionConfig {
            schema: "APP".into(),
            ..SessionConfig::mysql()
        },
    )
    .unwrap();
    assert!(rows(&mut bob, "SHOW TABLES").is_empty());
    assert!(rows(&mut bob, "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA <> 'information_schema'").is_empty());
    assert!(bob.execute("SHOW COLUMNS FROM secret_t", &[]).is_err());
    assert!(bob.execute("SHOW CREATE TABLE secret_t", &[]).is_err());

    owner
        .execute("GRANT SELECT ON app.shared_t TO bob", &[])
        .unwrap();
    owner
        .execute("GRANT SELECT ON app.shared_v TO PUBLIC", &[])
        .unwrap();
    let mut names: Vec<String> = rows(&mut bob, "SHOW TABLES")
        .into_iter()
        .map(|row| varchar(&row[0]).to_string())
        .collect();
    names.sort();
    assert_eq!(names, vec!["shared_t", "shared_v"]);
    let mut dict: Vec<String> = rows(
        &mut bob,
        "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'app'",
    )
    .into_iter()
    .map(|row| varchar(&row[0]).to_string())
    .collect();
    dict.sort();
    assert_eq!(dict, names);
    assert_eq!(rows(&mut bob, "SHOW COLUMNS FROM shared_t").len(), 1);
    assert_eq!(rows(&mut bob, "SHOW CREATE TABLE shared_t").len(), 1);

    // A role grant makes the secret table visible; revoking hides it again.
    owner
        .execute("GRANT SELECT ON app.secret_t TO readers", &[])
        .unwrap();
    owner.execute("GRANT readers TO bob", &[]).unwrap();
    names = rows(&mut bob, "SHOW TABLES")
        .into_iter()
        .map(|row| varchar(&row[0]).to_string())
        .collect();
    names.sort();
    assert_eq!(names, vec!["secret_t", "shared_t", "shared_v"]);
    owner
        .execute("REVOKE SELECT ON app.secret_t FROM readers", &[])
        .unwrap();
    names = rows(&mut bob, "SHOW TABLES")
        .into_iter()
        .map(|row| varchar(&row[0]).to_string())
        .collect();
    names.sort();
    assert_eq!(names, vec!["shared_t", "shared_v"]);

    // Dropping and recreating a view under the same name purges its grants:
    // the new object is hidden until granted again.
    owner.execute("DROP VIEW app.shared_v", &[]).unwrap();
    owner
        .execute(
            "CREATE VIEW app.shared_v AS SELECT id FROM app.shared_t",
            &[],
        )
        .unwrap();
    names = rows(&mut bob, "SHOW TABLES")
        .into_iter()
        .map(|row| varchar(&row[0]).to_string())
        .collect();
    assert_eq!(names, vec!["shared_t"]);
    assert!(bob.execute("SHOW CREATE TABLE shared_v", &[]).is_err());

    // Pooled reset keeps the principal and schema, so visibility stays exact.
    bob.reset().unwrap();
    assert_eq!(rows(&mut bob, "SHOW TABLES").len(), 1);
    owner
        .execute("REVOKE SELECT ON app.shared_t FROM bob", &[])
        .unwrap();
    assert!(rows(&mut bob, "SHOW TABLES").is_empty());
}

use trixdb_sql::EngineExt as _;

#[test]
fn mysql_referential_constraints_report_declared_actions() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE rc_parent (id INT PRIMARY KEY)",
        "CREATE TABLE rc_child (id INT PRIMARY KEY, a INT, b INT, c INT, d INT, \
         CONSTRAINT fk_cascade FOREIGN KEY (a) REFERENCES rc_parent(id) ON DELETE CASCADE ON UPDATE CASCADE, \
         CONSTRAINT fk_null FOREIGN KEY (b) REFERENCES rc_parent(id) ON DELETE SET NULL, \
         CONSTRAINT fk_restrict FOREIGN KEY (c) REFERENCES rc_parent(id) ON DELETE RESTRICT, \
         CONSTRAINT fk_default FOREIGN KEY (d) REFERENCES rc_parent(id))",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    let result = rows(
        &mut session,
        "SELECT CONSTRAINT_NAME, UPDATE_RULE, DELETE_RULE, TABLE_NAME, REFERENCED_TABLE_NAME FROM information_schema.REFERENTIAL_CONSTRAINTS WHERE TABLE_NAME = 'rc_child' ORDER BY CONSTRAINT_NAME",
    );
    let actual: Vec<_> = result
        .iter()
        .map(|r| {
            (
                varchar(&r[0]),
                varchar(&r[1]),
                varchar(&r[2]),
                varchar(&r[3]),
                varchar(&r[4]),
            )
        })
        .collect();
    assert_eq!(
        actual,
        vec![
            ("fk_cascade", "CASCADE", "CASCADE", "rc_child", "rc_parent"),
            (
                "fk_default",
                "NO ACTION",
                "NO ACTION",
                "rc_child",
                "rc_parent"
            ),
            ("fk_null", "NO ACTION", "SET NULL", "rc_child", "rc_parent"),
            (
                "fk_restrict",
                "NO ACTION",
                "RESTRICT",
                "rc_child",
                "rc_parent"
            ),
        ]
    );
}

#[test]
fn mysql_column_metadata_reports_declared_comments_and_defaults() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute(
            "CREATE TABLE metadata_columns (id INT AUTO_INCREMENT PRIMARY KEY, amount INT DEFAULT 7 COMMENT 'amount note', plain VARCHAR(20), label VARCHAR(20) DEFAULT 'hello')",
            &[],
        )
        .unwrap();
    let result = rows(
        &mut mysql,
        "SELECT COLUMN_NAME, COLUMN_DEFAULT, EXTRA, COLUMN_COMMENT, GENERATION_EXPRESSION, SRS_ID FROM information_schema.COLUMNS WHERE TABLE_NAME = 'metadata_columns' ORDER BY ORDINAL_POSITION",
    );
    assert_eq!(result.len(), 4);
    assert_eq!(varchar(&result[0][0]), "id");
    assert_eq!(result[0][1], Value::Null);
    assert_eq!(varchar(&result[0][2]), "auto_increment");
    assert_eq!(varchar(&result[0][3]), "");
    assert_eq!(varchar(&result[1][0]), "amount");
    assert_eq!(varchar(&result[1][1]), "7");
    assert_eq!(varchar(&result[1][3]), "amount note");
    assert_eq!(varchar(&result[1][4]), "");
    assert_eq!(result[1][5], Value::Null);
    assert_eq!(varchar(&result[2][0]), "plain");
    assert_eq!(result[2][1], Value::Null);
    assert_eq!(varchar(&result[2][3]), "");
    assert_eq!(varchar(&result[3][1]), "hello");
}

#[test]
fn mysql_composite_foreign_key_metadata_preserves_column_order() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE metadata_parent (a INT, b INT, PRIMARY KEY (a, b))",
        "CREATE TABLE metadata_child (id INT PRIMARY KEY, x INT, y INT, KEY ix_metadata (y DESC, x) COMMENT 'ordered', CONSTRAINT fk_metadata FOREIGN KEY (x, y) REFERENCES metadata_parent (a, b) ON UPDATE CASCADE ON DELETE SET NULL)",
    ] {
        mysql.execute(sql, &[]).unwrap();
    }
    let result = rows(
        &mut mysql,
        "SELECT COLUMN_NAME, ORDINAL_POSITION, POSITION_IN_UNIQUE_CONSTRAINT, REFERENCED_COLUMN_NAME FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_NAME = 'metadata_child' AND CONSTRAINT_NAME = 'fk_metadata' ORDER BY ORDINAL_POSITION",
    );
    assert_eq!(
        result,
        vec![
            vec![
                Value::Varchar("x".into()),
                Value::Int64(1),
                Value::Int64(1),
                Value::Varchar("a".into())
            ],
            vec![
                Value::Varchar("y".into()),
                Value::Int64(2),
                Value::Int64(2),
                Value::Varchar("b".into())
            ],
        ]
    );
    let indexes = rows(
        &mut mysql,
        "SELECT COLUMN_NAME, SEQ_IN_INDEX, COLLATION, INDEX_COMMENT FROM information_schema.STATISTICS WHERE TABLE_NAME = 'metadata_child' AND INDEX_NAME = 'ix_metadata' ORDER BY SEQ_IN_INDEX",
    );
    assert_eq!(
        indexes,
        vec![
            vec![
                Value::Varchar("y".into()),
                Value::Int64(1),
                Value::Varchar("D".into()),
                Value::Varchar("ordered".into())
            ],
            vec![
                Value::Varchar("x".into()),
                Value::Int64(2),
                Value::Varchar("A".into()),
                Value::Varchar("ordered".into())
            ],
        ]
    );
    let referenced = rows(
        &mut mysql,
        "SELECT UNIQUE_CONSTRAINT_NAME, UPDATE_RULE, DELETE_RULE, REFERENCED_TABLE_NAME FROM information_schema.REFERENTIAL_CONSTRAINTS WHERE TABLE_NAME = 'metadata_child' AND CONSTRAINT_NAME = 'fk_metadata'",
    );
    assert_eq!(
        referenced,
        vec![vec![
            Value::Varchar("PRIMARY".into()),
            Value::Varchar("CASCADE".into()),
            Value::Varchar("SET NULL".into()),
            Value::Varchar("metadata_parent".into()),
        ]]
    );
}

#[test]
fn mysql_named_primary_key_reports_primary_in_index_and_reference_metadata() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE named_parent (a INT, b INT, CONSTRAINT pk_named PRIMARY KEY (a, b))",
        "CREATE TABLE named_child (id INT PRIMARY KEY, x INT, y INT, CONSTRAINT fk_named FOREIGN KEY (x, y) REFERENCES named_parent (a, b))",
    ] {
        mysql.execute(sql, &[]).unwrap();
    }
    let indexes = rows(
        &mut mysql,
        "SELECT INDEX_NAME, COLUMN_NAME FROM information_schema.STATISTICS WHERE TABLE_NAME = 'named_parent' ORDER BY SEQ_IN_INDEX",
    );
    assert_eq!(
        indexes,
        vec![
            vec![Value::Varchar("PRIMARY".into()), Value::Varchar("a".into())],
            vec![Value::Varchar("PRIMARY".into()), Value::Varchar("b".into())],
        ]
    );
    assert_eq!(
        rows(
            &mut mysql,
            "SELECT UNIQUE_CONSTRAINT_NAME FROM information_schema.REFERENTIAL_CONSTRAINTS WHERE TABLE_NAME = 'named_child'",
        ),
        vec![vec![Value::Varchar("PRIMARY".into())]]
    );
}

#[test]
fn mysql_check_constraints_are_visible_to_schema_tools() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql.execute(
        "CREATE TABLE check_metadata (id INT PRIMARY KEY, amount INT, CONSTRAINT ck_amount CHECK (amount >= 0))",
        &[],
    ).unwrap();
    let checks = rows(
        &mut mysql,
        "SELECT CONSTRAINT_CATALOG, CONSTRAINT_SCHEMA, CONSTRAINT_NAME, CHECK_CLAUSE FROM information_schema.CHECK_CONSTRAINTS WHERE CONSTRAINT_NAME = 'ck_amount'",
    );
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0][0], Value::Varchar("def".into()));
    assert_eq!(checks[0][1], Value::Varchar("default".into()));
    assert_eq!(checks[0][2], Value::Varchar("ck_amount".into()));
    assert!(matches!(&checks[0][3], Value::Varchar(clause) if clause.contains(">=")));
}

#[test]
fn mysql_schema_tools_can_discover_dictionary_tables() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    assert_eq!(
        rows(
            &mut mysql,
            "SELECT TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'information_schema' AND TABLE_NAME = 'CHECK_CONSTRAINTS'",
        ),
        vec![vec![Value::Varchar("SYSTEM VIEW".into())]]
    );
}

#[test]
fn mysql_writes_oracle_date_with_seconds_and_compares_typed_binds() {
    use trixdb_core::{DataType, datetime::parse_timestamp};
    use trixdb_sql::{BoundParam, StatementRef};

    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute(
            "CREATE TABLE date_bridge (id INTEGER PRIMARY KEY, tv DATE)",
            &[],
        )
        .unwrap();
    oracle.commit().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    let first = parse_timestamp("2026-12-18 10:15:30").unwrap();
    let second = parse_timestamp("2026-12-19 17:45:12").unwrap();
    let timestamp = |v| {
        BoundParam::value(Value::Timestamp(v)).with_data_type(DataType::Timestamp { precision: 6 })
    };
    mysql
        .execute_statement_ref(
            StatementRef::Sql("INSERT INTO date_bridge VALUES (?, ?)"),
            &[
                BoundParam::value(Value::Int64(1)),
                timestamp(first + 123_456),
            ],
        )
        .unwrap();
    mysql.commit().unwrap();
    let result = mysql
        .execute_statement_ref(
            StatementRef::Sql("SELECT tv FROM date_bridge WHERE tv = ?"),
            &[timestamp(first)],
        )
        .unwrap();
    let Outcome::Rows(cursor) = result.outcome else {
        panic!("expected rows")
    };
    assert_eq!(
        cursor.into_rows().unwrap()[0].values,
        vec![Value::Timestamp(first)]
    );
    mysql
        .execute_statement_ref(
            StatementRef::Sql("UPDATE date_bridge SET tv = ? WHERE id = 1"),
            &[timestamp(second + 987_654)],
        )
        .unwrap();
    mysql.commit().unwrap();
    oracle.rollback().unwrap();
    assert_eq!(
        rows(&mut oracle, "SELECT tv FROM date_bridge WHERE id = 1"),
        vec![vec![Value::Timestamp(second)]]
    );

    // A MySQL-declared DATE still has a calendar-only domain.
    mysql
        .execute(
            "CREATE TABLE calendar_only (id INT PRIMARY KEY, tv DATE)",
            &[],
        )
        .unwrap();
    mysql
        .execute_statement_ref(
            StatementRef::Sql("INSERT INTO calendar_only VALUES (1, ?)"),
            &[timestamp(first)],
        )
        .unwrap();
    mysql.commit().unwrap();
    assert_eq!(
        rows(&mut mysql, "SELECT tv FROM calendar_only"),
        vec![vec![Value::Timestamp(
            parse_timestamp("2026-12-18").unwrap()
        )]]
    );
}

#[test]
fn oracle_interval_uses_native_syntax_and_rejects_mysql_range_columns() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle.execute(
        "CREATE TABLE native_intervals (id NUMBER, tv DATE, PRIMARY KEY (id, tv)) PARTITION BY RANGE (tv) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) RETENTION (NUMTOYMINTERVAL(2, 'MONTH'))",
        &[],
    ).unwrap();
    oracle.commit().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute(
            "INSERT INTO native_intervals VALUES (1, '2026-12-18 10:15:30')",
            &[],
        )
        .unwrap();
    mysql.commit().unwrap();
    oracle.rollback().unwrap();
    assert_eq!(
        rows(&mut oracle, "SELECT id FROM native_intervals"),
        vec![vec![Value::Int64(1)]]
    );
    for clause in [
        "RANGE COLUMNS(tv) INTERVAL 1 MONTH",
        "RANGE COLUMNS(tv, id) INTERVAL 1 MONTH",
        "RANGE (tv) INTERVAL 1 MONTH",
        "RANGE COLUMNS(tv)",
    ] {
        let sql =
            format!("CREATE TABLE invalid_interval (id NUMBER, tv DATE) PARTITION BY {clause}");
        assert!(oracle.execute(&sql, &[]).is_err(), "{clause}");
        oracle.rollback().unwrap();
    }
}

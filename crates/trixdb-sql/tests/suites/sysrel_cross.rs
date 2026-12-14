//! Cross-dialect system relation verification (architecture invariant 5):
//! objects created through one dialect are inspected through the other,
//! representations are individually correct, and dictionary names do not
//! leak across dialects.

use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

async fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut cursor) = session
        .execute(sql, &[])
        .await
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

#[tokio::test]
async fn information_schema_reports_mysql_created_objects_with_declared_spelling() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute("CREATE TABLE mytab(id INTEGER PRIMARY KEY, label VARCHAR(40) NOT NULL)", &[])
        .await
        .unwrap();
    mysql.commit().await.unwrap();

    // TABLES: declared spelling, BASE TABLE type, engine name.
    let result = rows(
        &mut mysql,
        "SELECT TABLE_NAME, TABLE_TYPE, ENGINE FROM information_schema.TABLES WHERE TABLE_NAME = 'mytab'",
    )
    .await;
    assert_eq!(result.len(), 1, "one row for mytab: {result:?}");
    assert_eq!(varchar(&result[0][0]), "mytab");
    assert_eq!(varchar(&result[0][1]), "BASE TABLE");
    assert_eq!(varchar(&result[0][2]), "TrixDB");

    // COLUMNS: ordinal positions, nullability, mysql type names.
    let result = rows(
        &mut mysql,
        "SELECT COLUMN_NAME, ORDINAL_POSITION, IS_NULLABLE, DATA_TYPE, COLUMN_KEY \
         FROM information_schema.COLUMNS WHERE TABLE_NAME = 'mytab' ORDER BY ORDINAL_POSITION",
    )
    .await;
    assert_eq!(result.len(), 2);
    assert_eq!(varchar(&result[0][0]), "id");
    assert_eq!(result[0][1], Value::Int64(1));
    assert_eq!(varchar(&result[0][2]), "NO");
    assert_eq!(varchar(&result[0][3]), "bigint");
    assert_eq!(varchar(&result[0][4]), "PRI");
    assert_eq!(varchar(&result[1][0]), "label");
    assert_eq!(varchar(&result[1][2]), "NO");
    assert_eq!(varchar(&result[1][3]), "varchar");

    // SCHEMATA includes the session namespace.
    let result = rows(&mut mysql, "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA").await;
    assert!(!result.is_empty(), "schemata non-empty");

    // TABLE_CONSTRAINTS / KEY_COLUMN_USAGE / STATISTICS reflect the PK.
    let result = rows(
        &mut mysql,
        "SELECT CONSTRAINT_NAME, CONSTRAINT_TYPE FROM information_schema.TABLE_CONSTRAINTS WHERE TABLE_NAME = 'mytab'",
    )
    .await;
    assert_eq!(result.len(), 1);
    assert_eq!(varchar(&result[0][0]), "PRIMARY");
    assert_eq!(varchar(&result[0][1]), "PRIMARY KEY");

    let result = rows(
        &mut mysql,
        "SELECT COLUMN_NAME, ORDINAL_POSITION FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_NAME = 'mytab'",
    )
    .await;
    assert_eq!(result.len(), 1);
    assert_eq!(varchar(&result[0][0]), "id");

    let result = rows(
        &mut mysql,
        "SELECT INDEX_NAME, COLUMN_NAME, NON_UNIQUE FROM information_schema.STATISTICS WHERE TABLE_NAME = 'mytab'",
    )
    .await;
    assert_eq!(result.len(), 1);
    assert_eq!(varchar(&result[0][0]), "PRIMARY");
    assert_eq!(varchar(&result[0][1]), "id");
    assert_eq!(result[0][2], Value::Int64(0));
}

#[tokio::test]
async fn cross_dialect_same_object_identity_visible() {
    let engine = Engine::in_memory().unwrap();
    // Create through Oracle; inspect through MySQL and vice versa â€” the same
    // underlying objects, two correct representations.
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute("CREATE TABLE shared_items(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    oracle
        .execute("INSERT INTO shared_items VALUES (1, 10)", &[])
        .await
        .unwrap();
    oracle.commit().await.unwrap();

    // Oracle representation: canonical uppercase, USER_TABLES shape.
    let result = rows(&mut oracle, "SELECT TABLE_NAME FROM USER_TABLES").await;
    assert!(
        result.iter().any(|r| varchar(&r[0]) == "SHARED_ITEMS"),
        "oracle sees SHARED_ITEMS uppercase: {result:?}"
    );

    // MySQL representation of the same object: information_schema row for
    // the same underlying table. The declared spelling was lowercase in the
    // Oracle DDL text, but Oracle's folding means the declared identity of
    // an unquoted Oracle object IS uppercase â€” the spelling capture records
    // what was written, and information_schema displays it. Either way the
    // object identity is one: data inserted through Oracle reads in MySQL.
    let mut mysql = engine.session(SessionConfig::mysql());
    let result = rows(
        &mut mysql,
        "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_TYPE = 'BASE TABLE'",
    )
    .await;
    assert!(
        result.iter().any(|r| varchar(&r[0]).eq_ignore_ascii_case("shared_items")),
        "mysql sees the same table: {result:?}"
    );
    let result = rows(&mut mysql, "SELECT id, v FROM shared_items").await;
    assert_eq!(result, vec![vec![Value::Int64(1), Value::Int64(10)]]);

    // Snapshot isolation is real: the Oracle session's open transaction
    // reads its own pinned catalog cut, so cross-session DDL committed
    // afterwards is visible only in a new transaction. This is correctness,
    // not a propagation failure.
    oracle.commit().await.unwrap();

    // And reverse: create in MySQL, read in Oracle.
    mysql
        .execute("CREATE TABLE reverse_items(id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    mysql
        .execute("INSERT INTO reverse_items VALUES (7)", &[])
        .await
        .unwrap();
    mysql.commit().await.unwrap();
    let result = rows(&mut oracle, "SELECT id FROM reverse_items").await;
    assert_eq!(result, vec![vec![Value::Int64(7)]]);
    // Oracle dictionary reports it under Oracle naming rules.
    let result = rows(&mut oracle, "SELECT TABLE_NAME FROM USER_TABLES").await;
    assert!(
        result.iter().any(|r| varchar(&r[0]) == "REVERSE_ITEMS"),
        "oracle dictionary shows the mysql-created table canonicalized: {result:?}"
    );
}

#[tokio::test]
async fn dictionary_names_do_not_leak_across_dialects() {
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
            mysql.execute(sql, &[]).await.is_err(),
            "{sql} must not resolve in MySQL mode"
        );
    }
    // information_schema must not resolve in Oracle sessions.
    for sql in [
        "SELECT * FROM information_schema.TABLES",
        "SELECT * FROM information_schema.SCHEMATA",
    ] {
        assert!(
            oracle.execute(sql, &[]).await.is_err(),
            "{sql} must not resolve in Oracle mode"
        );
    }
    // Unqualified TABLES in MySQL is a user table reference, never the
    // dictionary â€” must fail as a missing table.
    assert!(
        mysql.execute("SELECT * FROM TABLES", &[]).await.is_err(),
        "unqualified TABLES is not the dictionary in MySQL"
    );
}

#[tokio::test]
async fn ddl_propagates_to_both_representations() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute("CREATE TABLE evolving(id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    mysql.commit().await.unwrap();

    let count = rows(
        &mut mysql,
        "SELECT COUNT(*) FROM information_schema.COLUMNS WHERE TABLE_NAME = 'evolving'",
    )
    .await;
    assert_eq!(count[0][0], Value::Int64(1));

    // NOTE: ALTER TABLE ADD COLUMN is not implemented in the engine for any
    // dialect (tracked engine capability gap, recorded in the oracle review
    // ledger) â€” ALTER-based propagation verifies when the capability exists.
    // The propagation proof here uses CREATE INDEX (a constraint-relevant
    // metadata change) and DROP below.
    mysql
        .execute("CREATE UNIQUE INDEX evolving_id_uq ON evolving(id)", &[])
        .await
        .unwrap();
    mysql.commit().await.unwrap();
    let count = rows(
        &mut mysql,
        "SELECT COUNT(*) FROM information_schema.STATISTICS WHERE TABLE_NAME = 'evolving'",
    )
    .await;
    assert_eq!(count[0][0], Value::Int64(2), "index creation propagates to STATISTICS");
    let count = rows(
        &mut mysql,
        "SELECT COUNT(*) FROM information_schema.TABLE_CONSTRAINTS WHERE TABLE_NAME = 'evolving'",
    )
    .await;
    // Corrected semantics (audit-b10419b constraint-provenance repair): a
    // plain CREATE UNIQUE INDEX is index metadata only â€” Oracle reports no
    // constraint for it. The count stays at the table's primary key alone.
    assert_eq!(
        count[0][0],
        Value::Int64(1),
        "bare unique index must NOT surface as a constraint"
    );

    let mut oracle = engine.session(SessionConfig::oracle());
    let count = rows(
        &mut oracle,
        "SELECT COUNT(*) FROM USER_TAB_COLUMNS WHERE TABLE_NAME = 'EVOLVING'",
    )
    .await;
    assert_eq!(count[0][0], Value::Int64(1), "oracle dictionary agrees on columns");
    let count = rows(
        &mut oracle,
        "SELECT COUNT(*) FROM USER_CONSTRAINTS WHERE TABLE_NAME = 'EVOLVING'",
    )
    .await;
    assert_eq!(
        count[0][0],
        Value::Int64(1),
        "oracle dictionary agrees: index-only unique index is not a constraint"
    );

    // DROP removes it everywhere.
    mysql.execute("DROP TABLE evolving", &[]).await.unwrap();
    mysql.commit().await.unwrap();
    let count = rows(
        &mut mysql,
        "SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_NAME = 'evolving'",
    )
    .await;
    assert_eq!(count[0][0], Value::Int64(0));
    // Same snapshot-isolation rule as above: end the Oracle transaction so
    // its next read observes the post-DROP catalog cut.
    oracle.commit().await.unwrap();
    let count = rows(&mut oracle, "SELECT COUNT(*) FROM USER_TABLES").await;
    assert_eq!(count[0][0], Value::Int64(0));
}

#[tokio::test]
async fn index_creation_propagates_to_statistics() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute("CREATE TABLE indexed_items(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    mysql
        .execute("CREATE INDEX v_ix ON indexed_items(v)", &[])
        .await
        .unwrap();
    mysql.commit().await.unwrap();
    let result = rows(
        &mut mysql,
        "SELECT INDEX_NAME, COLUMN_NAME, NON_UNIQUE FROM information_schema.STATISTICS WHERE TABLE_NAME = 'indexed_items' ORDER BY INDEX_NAME",
    )
    .await;
    assert_eq!(result.len(), 2, "primary alias + secondary index: {result:?}");
    assert!(
        result.iter().any(|r| varchar(&r[0]) == "v_ix" && varchar(&r[1]) == "v"),
        "secondary index row carries declared spelling: {result:?}"
    );
}

#[tokio::test]
async fn show_tables_columns_create_in_mysql_mode() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute("CREATE TABLE showme(id INTEGER PRIMARY KEY, label VARCHAR(40) NOT NULL)", &[])
        .await
        .unwrap();
    mysql.commit().await.unwrap();

    // SHOW TABLES: one column named Tables_in_<schema>, declared spellings.
    let result = rows(&mut mysql, "SHOW TABLES").await;
    assert!(
        result.iter().any(|r| varchar(&r[0]) == "showme"),
        "SHOW TABLES lists showme: {result:?}"
    );
    // LIKE filter narrows.
    let result = rows(&mut mysql, "SHOW TABLES LIKE 'show%'").await;
    assert_eq!(result.len(), 1);
    let result = rows(&mut mysql, "SHOW TABLES LIKE 'nomatch%'").await;
    assert!(result.is_empty());

    // SHOW COLUMNS: Field/Type/Null/Key/Default/Extra.
    let result = rows(&mut mysql, "SHOW COLUMNS FROM showme").await;
    assert_eq!(result.len(), 2, "two columns: {result:?}");
    assert_eq!(varchar(&result[0][0]), "id");
    assert_eq!(varchar(&result[0][1]), "bigint");
    assert_eq!(varchar(&result[0][2]), "NO");
    assert_eq!(varchar(&result[0][3]), "PRI");
    assert_eq!(varchar(&result[1][0]), "label");
    assert_eq!(varchar(&result[1][1]), "varchar(40)");

    // SHOW CREATE TABLE: executable-shaped DDL rendering.
    let result = rows(&mut mysql, "SHOW CREATE TABLE showme").await;
    assert_eq!(result.len(), 1);
    assert_eq!(varchar(&result[0][0]), "showme");
    let ddl = varchar(&result[0][1]);
    assert!(ddl.contains("CREATE TABLE `showme`"), "rendered ddl: {ddl}");
    assert!(ddl.contains("`id` bigint"), "rendered ddl: {ddl}");
    assert!(ddl.contains("`label` varchar(40) NOT NULL"), "rendered ddl: {ddl}");
    assert!(ddl.contains("PRIMARY KEY (`id`)"), "rendered ddl: {ddl}");
}

#[tokio::test]
async fn show_is_mysql_only() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    // SHOW is MySQL grammar; Oracle sessions must not execute it â€” either
    // the parse fails or the dispatch rejects. It must never silently work.
    assert!(
        oracle.execute("SHOW TABLES", &[]).await.is_err(),
        "SHOW TABLES must not execute in Oracle mode"
    );
}

#[tokio::test]
async fn prepared_plans_do_not_leak_across_dialects() {
    let engine = Engine::in_memory().unwrap();
    // Prepare under one dialect, execute under another: the fingerprint
    // includes the dialect and rejects cross-dialect reuse.
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute("CREATE TABLE fp_items(id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    oracle.commit().await.unwrap();
    let prepared = oracle.prepare("SELECT id FROM fp_items").await.unwrap();
    // Same text prepared in a MySQL session must compile independently.
    let mut mysql = engine.session(SessionConfig::mysql());
    let mysql_prepared = mysql.prepare("SELECT id FROM fp_items").await.unwrap();
    // The real fingerprint check: executing a handle prepared in one dialect
    // from a session of the other must fail with the dialect-mismatch error
    // rather than silently execute with wrong semantics.
    let cross = mysql.execute_prepared(&prepared, &[]).await;
    assert!(
        cross.is_err() && cross.unwrap_err().to_string().contains("different session context"),
        "cross-dialect prepared execution must be rejected"
    );
    // Both handles execute correctly in their own dialect.
    let Outcome::Rows(_) = oracle.execute_prepared(&prepared, &[]).await.unwrap().outcome else {
        panic!("oracle prepared executes");
    };
    let Outcome::Rows(_) = mysql.execute_prepared(&mysql_prepared, &[]).await.unwrap().outcome else {
        panic!("mysql prepared executes");
    };
}

#[tokio::test]
async fn memory_template_fork_preserves_metadata_and_spellings() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute("CREATE TABLE forkbase(id INTEGER PRIMARY KEY, note VARCHAR(20))", &[])
        .await
        .unwrap();
    mysql
        .execute("INSERT INTO forkbase VALUES (1, 'x')", &[])
        .await
        .unwrap();
    mysql.commit().await.unwrap();

    // Fork through the memory-template cut: the child sees identical
    // catalog state with spellings intact.
    let (image, pin) = engine.memory_template_cut().unwrap();
    let child_engine = Engine::from_template_child(
        image.open_storage().unwrap(),
        Default::default(),
        pin,
    )
    .unwrap();
    let mut child = child_engine.session(SessionConfig::mysql());
    let result = rows(
        &mut child,
        "SELECT TABLE_NAME, COLUMN_NAME FROM information_schema.COLUMNS WHERE TABLE_NAME = 'forkbase' ORDER BY ORDINAL_POSITION",
    )
    .await;
    assert_eq!(result.len(), 2);
    assert_eq!(varchar(&result[0][0]), "forkbase");
    assert_eq!(varchar(&result[0][1]), "id");
    assert_eq!(varchar(&result[1][1]), "note");
    // Data itself is visible.
    let result = rows(&mut child, "SELECT note FROM forkbase").await;
    assert_eq!(result, vec![vec![Value::Varchar("x".into())]]);
    // Oracle representation in the fork agrees.
    let mut child_oracle = child_engine.session(SessionConfig::oracle());
    let result = rows(&mut child_oracle, "SELECT TABLE_NAME FROM USER_TABLES").await;
    assert!(result.iter().any(|r| varchar(&r[0]) == "FORKBASE"));
}

#[tokio::test]
async fn persistent_reopen_preserves_metadata_and_spellings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let engine = Engine::open(&path).unwrap();
        let mut mysql = engine.session(SessionConfig::mysql());
        mysql
            .execute("CREATE TABLE persistme(id INTEGER PRIMARY KEY, tag VARCHAR(10))", &[])
            .await
            .unwrap();
        mysql
            .execute("CREATE UNIQUE INDEX tag_uq ON persistme(tag)", &[])
            .await
            .unwrap();
        mysql.commit().await.unwrap();
    }
    // Reopen: catalog reload through the versioned codec must restore the
    // declared spellings exactly â€” the codec carries them as optional TLV
    // fields (K1.3 evolution contract).
    let engine = Engine::open(&path).unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    let result = rows(
        &mut mysql,
        "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_TYPE = 'BASE TABLE'",
    )
    .await;
    assert!(
        result.iter().any(|r| varchar(&r[0]) == "persistme"),
        "spelling survives reopen: {result:?}"
    );
    let result = rows(
        &mut mysql,
        "SELECT INDEX_NAME, COLUMN_NAME FROM information_schema.STATISTICS WHERE TABLE_NAME = 'persistme' ORDER BY INDEX_NAME",
    )
    .await;
    assert!(
        result.iter().any(|r| varchar(&r[0]) == "tag_uq" && varchar(&r[1]) == "tag"),
        "index spelling survives reopen: {result:?}"
    );
    let result = rows(&mut mysql, "SHOW CREATE TABLE persistme").await;
    assert!(varchar(&result[0][1]).contains("CREATE TABLE `persistme`"));
}

//! MySQL definitions whose failure leaves nothing to compare in the corpus.

use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

fn rows_of(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let execution = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql} failed: {e}"));
    let Outcome::Rows(rows) = execution.outcome else {
        panic!("rows expected for {sql}");
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

#[test]
fn derived_columns_collide_without_regard_to_case() {
    let mut session = Engine::in_memory().unwrap().session(SessionConfig::mysql());
    session.execute("CREATE TABLE t (id INT)", &[]).unwrap();
    let error = session
        .execute("CREATE TABLE c AS SELECT id AS a, id AS A FROM t", &[])
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&error), 1060);
    assert!(session.execute("SELECT * FROM c", &[]).is_err());
}

#[test]
fn temporary_table_shadows_permanent_only_in_its_session() {
    let engine = Engine::in_memory().unwrap();
    let mut a = engine.session(SessionConfig::mysql());
    let mut b = engine.session(SessionConfig::mysql());
    a.execute("CREATE TABLE shadowed (v VARCHAR(10))", &[]).unwrap();
    a.execute("INSERT INTO shadowed VALUES ('perm')", &[])
        .unwrap();

    a.execute("CREATE TEMPORARY TABLE shadowed (id INT PRIMARY KEY, v INT)", &[])
        .unwrap();
    a.execute("INSERT INTO shadowed VALUES (1, 7)", &[]).unwrap();
    assert_eq!(
        rows_of(&mut a, "SELECT id, v FROM shadowed"),
        vec![vec![Value::Int64(1), Value::Int64(7)]]
    );
    // The permanent table is untouched and remains visible to other sessions.
    assert_eq!(
        rows_of(&mut b, "SELECT v FROM shadowed"),
        vec![vec![Value::Varchar("perm".into())]]
    );

    a.execute("UPDATE shadowed SET v = 8 WHERE id = 1", &[])
        .unwrap();
    assert_eq!(
        rows_of(&mut a, "SELECT v FROM shadowed"),
        vec![vec![Value::Int64(8)]]
    );
    a.execute("DELETE FROM shadowed WHERE id = 1", &[]).unwrap();
    assert!(rows_of(&mut a, "SELECT * FROM shadowed").is_empty());

    a.execute("DROP TEMPORARY TABLE shadowed", &[]).unwrap();
    assert_eq!(
        rows_of(&mut a, "SELECT v FROM shadowed"),
        vec![vec![Value::Varchar("perm".into())]]
    );
    assert_eq!(
        rows_of(&mut b, "SELECT v FROM shadowed"),
        vec![vec![Value::Varchar("perm".into())]]
    );

    // Plain DROP TABLE also drops the shadowing temporary table first.
    a.execute("CREATE TEMPORARY TABLE shadowed (v INT)", &[])
        .unwrap();
    a.execute("INSERT INTO shadowed VALUES (9)", &[]).unwrap();
    a.execute("DROP TABLE shadowed", &[]).unwrap();
    assert_eq!(
        rows_of(&mut a, "SELECT v FROM shadowed"),
        vec![vec![Value::Varchar("perm".into())]]
    );
}

#[test]
fn temporary_table_lifetime_is_session_and_close() {
    let engine = Engine::in_memory().unwrap();
    let mut a = engine.session(SessionConfig::mysql());
    let mut b = engine.session(SessionConfig::mysql());
    a.execute("CREATE TEMPORARY TABLE only_tmp (id INT)", &[])
        .unwrap();
    a.execute("INSERT INTO only_tmp VALUES (1)", &[]).unwrap();
    assert_eq!(
        rows_of(&mut a, "SELECT id FROM only_tmp"),
        vec![vec![Value::Int64(1)]]
    );
    let invisible = b.execute("SELECT * FROM only_tmp", &[]).unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&invisible), 1146);

    a.reset().unwrap();
    let after_reset = a.execute("SELECT * FROM only_tmp", &[]).unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&after_reset), 1146);
    drop(a);
    let mut c = engine.session(SessionConfig::mysql());
    let after_close = c.execute("SELECT * FROM only_tmp", &[]).unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&after_close), 1146);
}

#[test]
fn temporary_table_ddl_does_not_commit_and_rolls_back_rows() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    s.execute("CREATE TABLE permanent_rows (id INT)", &[])
        .unwrap();
    s.execute("CREATE TEMPORARY TABLE tmp_tx (id INT)", &[])
        .unwrap();
    s.execute("INSERT INTO tmp_tx VALUES (1)", &[]).unwrap();
    s.execute("INSERT INTO tmp_tx VALUES (2)", &[]).unwrap();
    s.execute("DELETE FROM tmp_tx WHERE id = 2", &[])
        .unwrap();
    s.commit().unwrap();
    assert_eq!(
        rows_of(&mut s, "SELECT id FROM tmp_tx"),
        vec![vec![Value::Int64(1)]]
    );

    // Temp rows follow transaction rollback and commit without being stored.
    s.execute("START TRANSACTION", &[]).unwrap();
    s.execute("INSERT INTO tmp_tx VALUES (3)", &[]).unwrap();
    s.rollback().unwrap();
    assert_eq!(
        rows_of(&mut s, "SELECT id FROM tmp_tx"),
        vec![vec![Value::Int64(1)]]
    );
    s.execute("START TRANSACTION", &[]).unwrap();
    s.execute("INSERT INTO tmp_tx VALUES (4)", &[]).unwrap();
    s.commit().unwrap();
    assert_eq!(
        rows_of(&mut s, "SELECT id FROM tmp_tx ORDER BY id"),
        vec![vec![Value::Int64(1)], vec![Value::Int64(4)]]
    );

    // Creating a temporary table leaves an open transaction to roll back.
    s.execute("START TRANSACTION", &[]).unwrap();
    s.execute("INSERT INTO permanent_rows VALUES (90)", &[])
        .unwrap();
    s.execute("CREATE TEMPORARY TABLE tmp_nc (x INT)", &[])
        .unwrap();
    s.rollback().unwrap();
    assert!(rows_of(&mut s, "SELECT * FROM permanent_rows").is_empty());
    assert!(rows_of(&mut s, "SELECT * FROM tmp_nc").is_empty());

    // Temporary DDL is not undone by rollback.
    s.execute("START TRANSACTION", &[]).unwrap();
    s.execute("CREATE TEMPORARY TABLE created_in_tx (x INT)", &[])
        .unwrap();
    s.rollback().unwrap();
    s.execute("INSERT INTO created_in_tx VALUES (5)", &[])
        .unwrap();
    assert_eq!(
        rows_of(&mut s, "SELECT x FROM created_in_tx"),
        vec![vec![Value::Int64(5)]]
    );
    s.execute("START TRANSACTION", &[]).unwrap();
    s.execute("DROP TEMPORARY TABLE created_in_tx", &[])
        .unwrap();
    s.rollback().unwrap();
    assert_eq!(
        trixdb_sql::mysql::code(&s.execute("SELECT * FROM created_in_tx", &[]).unwrap_err()),
        1146
    );

    // Dropping a temporary table also leaves the open transaction pending.
    s.execute("START TRANSACTION", &[]).unwrap();
    s.execute("INSERT INTO permanent_rows VALUES (91)", &[])
        .unwrap();
    s.execute("CREATE TEMPORARY TABLE tmp_drop (x INT)", &[])
        .unwrap();
    s.execute("DROP TEMPORARY TABLE tmp_drop", &[]).unwrap();
    s.rollback().unwrap();
    assert!(rows_of(&mut s, "SELECT * FROM permanent_rows").is_empty());

    // Plain DROP TABLE addresses a temporary table of that name first and,
    // while doing so, does not implicitly commit either.
    s.execute("START TRANSACTION", &[]).unwrap();
    s.execute("INSERT INTO permanent_rows VALUES (92)", &[])
        .unwrap();
    s.execute("CREATE TEMPORARY TABLE tmp_plain (x INT)", &[])
        .unwrap();
    s.execute("DROP TABLE tmp_plain", &[]).unwrap();
    s.rollback().unwrap();
    assert!(rows_of(&mut s, "SELECT * FROM permanent_rows").is_empty());
    assert_eq!(
        trixdb_sql::mysql::code(&s.execute("SELECT * FROM tmp_plain", &[]).unwrap_err()),
        1146
    );
}

#[test]
fn temporary_table_errors_and_ctas_like() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    s.execute("CREATE TABLE base_tmp (id INT, v VARCHAR(10))", &[])
        .unwrap();
    s.execute("INSERT INTO base_tmp VALUES (1, 'a')", &[])
        .unwrap();
    s.execute(
        "CREATE TEMPORARY TABLE copied_tmp AS SELECT id, v FROM base_tmp",
        &[],
    )
    .unwrap();
    assert_eq!(
        rows_of(&mut s, "SELECT id, v FROM copied_tmp"),
        vec![vec![Value::Int64(1), Value::Varchar("a".into())]]
    );
    s.execute("CREATE TEMPORARY TABLE like_tmp LIKE copied_tmp", &[])
        .unwrap();
    s.execute("INSERT INTO like_tmp VALUES (2, 'b')", &[])
        .unwrap();
    assert_eq!(
        rows_of(&mut s, "SELECT id, v FROM like_tmp"),
        vec![vec![Value::Int64(2), Value::Varchar("b".into())]]
    );

    let duplicate = s
        .execute("CREATE TEMPORARY TABLE copied_tmp (id INT)", &[])
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&duplicate), 1050);
    s.execute(
        "CREATE TEMPORARY TABLE IF NOT EXISTS copied_tmp (id INT)",
        &[],
    )
    .unwrap();

    let missing = s
        .execute("DROP TEMPORARY TABLE no_such_temp", &[])
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&missing), 1051);
    s.execute("DROP TEMPORARY TABLE IF EXISTS no_such_temp", &[])
        .unwrap();

    // CREATE TABLE may still define the permanent table under a temporary name.
    s.execute("CREATE TEMPORARY TABLE mixed (x INT)", &[])
        .unwrap();
    s.execute("CREATE TABLE mixed (x VARCHAR(5))", &[])
        .unwrap();
    s.execute("DROP TEMPORARY TABLE mixed", &[]).unwrap();
    s.execute("INSERT INTO mixed VALUES ('perm')", &[])
        .unwrap();
    assert_eq!(
        rows_of(&mut s, "SELECT x FROM mixed"),
        vec![vec![Value::Varchar("perm".into())]]
    );
    s.execute("DROP TABLE mixed", &[]).unwrap();
}

#[test]
fn temporary_tables_are_private_between_sessions_and_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    {
        let engine = Engine::open(dir.path()).unwrap();
        let mut a = engine.session(SessionConfig::mysql());
        let mut b = engine.session(SessionConfig::mysql());
        a.execute("CREATE TABLE shared_name (v VARCHAR(10))", &[])
            .unwrap();
        a.execute("INSERT INTO shared_name VALUES ('perm')", &[])
            .unwrap();
        for (session, value) in [(&mut a, 1_i64), (&mut b, 2_i64)] {
            session
                .execute("CREATE TEMPORARY TABLE private_tmp (id INT PRIMARY KEY)", &[])
                .unwrap();
            session
                .execute("CREATE TEMPORARY TABLE shared_name (id INT)", &[])
                .unwrap();
            session
                .execute(
                    &format!("INSERT INTO private_tmp VALUES ({value})"),
                    &[],
                )
                .unwrap();
            session
                .execute(
                    &format!("INSERT INTO shared_name VALUES ({value})"),
                    &[],
                )
                .unwrap();
            session.commit().unwrap();
        }
        assert_eq!(
            rows_of(&mut a, "SELECT id FROM private_tmp"),
            vec![vec![Value::Int64(1)]]
        );
        assert_eq!(
            rows_of(&mut b, "SELECT id FROM private_tmp"),
            vec![vec![Value::Int64(2)]]
        );
        assert_eq!(
            rows_of(&mut a, "SELECT id FROM shared_name"),
            vec![vec![Value::Int64(1)]]
        );
        assert_eq!(
            rows_of(&mut b, "SELECT id FROM shared_name"),
            vec![vec![Value::Int64(2)]]
        );
    }
    let engine = Engine::open(dir.path()).unwrap();
    let mut reopened = engine.session(SessionConfig::mysql());
    assert_eq!(
        rows_of(&mut reopened, "SELECT v FROM shared_name"),
        vec![vec![Value::Varchar("perm".into())]]
    );
    let absent = reopened
        .execute("SELECT * FROM private_tmp", &[])
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&absent), 1146);
}

#[test]
fn temporary_table_prepared_and_autocommit_reads_use_the_session_cut() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    s.execute("CREATE TABLE prep_shadow (v INT)", &[]).unwrap();
    s.execute("INSERT INTO prep_shadow VALUES (1)", &[]).unwrap();
    let prepared = s.prepare("SELECT v FROM prep_shadow").unwrap();
    let execute = |session: &mut Session, handle: &trixdb_sql::Prepared| -> Value {
        let execution = session.execute_prepared(handle, &[]).unwrap();
        let Outcome::Rows(cursor) = execution.outcome else {
            panic!("rows expected");
        };
        cursor.into_rows().unwrap()[0].values[0].clone()
    };
    assert_eq!(execute(&mut s, &prepared), Value::Int64(1));
    s.execute("CREATE TEMPORARY TABLE prep_shadow (v VARCHAR(5))", &[])
        .unwrap();
    // A handle compiled against the permanent table is stale on the new cut.
    assert!(s.execute_prepared(&prepared, &[]).is_err());
    let temp_prepared = s.prepare("SELECT v FROM prep_shadow").unwrap();
    s.execute("INSERT INTO prep_shadow VALUES ('t')", &[])
        .unwrap();
    assert_eq!(
        execute(&mut s, &temp_prepared),
        Value::Varchar("t".into())
    );
    // Autocommit reads of a temporary table must use the session cut even
    // before any row is present.
    s.execute("CREATE TEMPORARY TABLE empty_tmp (x INT)", &[])
        .unwrap();
    assert!(rows_of(&mut s, "SELECT x FROM empty_tmp").is_empty());
    // MySQL keeps temporary tables out of SHOW TABLES and INFORMATION_SCHEMA
    // while SHOW CREATE reports that the definition is temporary.
    assert!(rows_of(&mut s, "SHOW TABLES LIKE 'empty_tmp'").is_empty());
    assert_eq!(
        rows_of(
            &mut s,
            "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = DATABASE() AND table_name = 'empty_tmp'"
        ),
        vec![vec![Value::Int64(0)]]
    );
    let shown = rows_of(&mut s, "SHOW CREATE TABLE empty_tmp");
    let Value::Varchar(ddl) = &shown[0][1] else {
        panic!("ddl text expected");
    };
    assert!(ddl.starts_with("CREATE TEMPORARY TABLE"), "{ddl}");
}

#[test]
fn an_oracle_number_is_shown_as_a_type_that_holds_it() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute(
            "CREATE TABLE n (free NUMBER, whole NUMBER(5), money NUMBER(7,2), thousands NUMBER(5,-3), small NUMBER(2,5))",
            &[],
        )
        .unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    let trixdb_sql::Outcome::Rows(cursor) = mysql
        .execute(
            "SELECT COLUMN_TYPE, NUMERIC_PRECISION, NUMERIC_SCALE FROM information_schema.COLUMNS WHERE TABLE_NAME = 'n' ORDER BY ORDINAL_POSITION",
            &[],
        )
        .unwrap()
        .outcome
    else {
        panic!("expected rows");
    };
    let shown: Vec<String> = cursor
        .into_rows()
        .unwrap()
        .iter()
        .map(|row| format!("{:?}", row.values))
        .collect();
    let wanted = [(65, 27), (5, 0), (7, 2), (8, 0), (5, 5)]
        .map(|(p, s)| format!("[Varchar(\"decimal({p},{s})\"), Int64({p}), Int64({s})]"));
    assert_eq!(shown, wanted);
}

#[test]
fn spatial_index_create_query_and_metadata() {
    let mut session = Engine::in_memory().unwrap().session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE sp_idx (id INT PRIMARY KEY, g POINT NOT NULL, SPATIAL INDEX sp_g (g))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO sp_idx VALUES (1, ST_GeomFromText('POINT(1 1)'))",
            &[],
        )
        .unwrap();
    let rows = rows_of(
        &mut session,
        "SELECT ST_AsText(g) FROM sp_idx WHERE ST_Contains(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), g)",
    );
    assert_eq!(
        rows,
        vec![vec![Value::Varchar("POINT(1 1)".into())]]
    );
    let rows = rows_of(
        &mut session,
        "SELECT INDEX_NAME, INDEX_TYPE, SUB_PART FROM information_schema.statistics WHERE table_name = 'sp_idx' AND index_name = 'sp_g'",
    );
    assert_eq!(
        rows,
        vec![vec![
            Value::Varchar("sp_g".into()),
            Value::Varchar("SPATIAL".into()),
            Value::Int64(32),
        ]]
    );
    let rows = rows_of(&mut session, "SHOW CREATE TABLE sp_idx");
    let Value::Varchar(ddl) = &rows[0][1] else {
        panic!("ddl text expected");
    };
    assert!(
        ddl.contains("SPATIAL KEY `sp_g` (`g`)"),
        "spatial key renders: {ddl}"
    );
    let error = session
        .execute("CREATE TABLE sp_null (g POINT, SPATIAL INDEX (g))", &[])
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&error), 1252);
    let error = session
        .execute(
            "CREATE TABLE sp_int (g INT NOT NULL, SPATIAL INDEX (g))",
            &[],
        )
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&error), 1687);
    session
        .execute("CREATE TABLE sp_geom (id INT, g GEOMETRY)", &[])
        .unwrap();
    session
        .execute(
            "ALTER TABLE sp_geom ADD COLUMN p POINT NOT NULL",
            &[],
        )
        .unwrap();
    session
        .execute("ALTER TABLE sp_geom ADD SPATIAL INDEX sp_p (p)", &[])
        .unwrap();
    let rows = rows_of(
        &mut session,
        "SELECT INDEX_NAME, INDEX_TYPE FROM information_schema.statistics WHERE table_name = 'sp_geom' AND index_name = 'sp_p'",
    );
    assert_eq!(
        rows,
        vec![vec![
            Value::Varchar("sp_p".into()),
            Value::Varchar("SPATIAL".into()),
        ]]
    );
}

#[test]
fn spatial_buffer_srid_and_geometry_type_column() {
    let mut session = Engine::in_memory().unwrap().session(SessionConfig::mysql());
    let rows = rows_of(
        &mut session,
        "SELECT ST_AsText(ST_Buffer(ST_GeomFromText('POINT(0 0)'), 1))",
    );
    assert_eq!(
        rows,
        vec![vec![Value::Varchar(
            "POLYGON((1 0,0.9807852804032312 0.19509032201612436,0.9238795325112882 0.3826834323650863,0.8314696123025472 0.5555702330195993,0.7071067811865499 0.7071067811865451,0.5555702330196048 0.8314696123025435,0.38268343236509245 0.9238795325112856,0.1950903220161309 0.9807852804032299,2.4808382392282726e-15 1,-0.19509032201612606 0.9807852804032309,-0.3826834323650879 0.9238795325112875,-0.5555702330196007 0.8314696123025462,-0.7071067811865464 0.7071067811865487,-0.8314696123025445 0.5555702330196034,-0.9238795325112863 0.3826834323650909,-0.9807852804032302 0.19509032201612922,-1 7.657137397853899e-16,-0.9807852804032305 -0.19509032201612772,-0.9238795325112868 -0.38268343236508945,-0.8314696123025453 -0.5555702330196022,-0.7071067811865475 -0.7071067811865476,-0.555570233019602 -0.8314696123025455,-0.3826834323650897 -0.9238795325112867,-0.1950903220161282 -0.9807852804032304,6.123233995736766e-17 -1,0.19509032201612833 -0.9807852804032304,0.38268343236508984 -0.9238795325112867,0.5555702330196023 -0.8314696123025452,0.7071067811865476 -0.7071067811865475,0.8314696123025452 -0.5555702330196022,0.9238795325112867 -0.3826834323650898,0.9807852804032304 -0.19509032201612825,1 0))".into()
        )]]
    );
    let rows = rows_of(
        &mut session,
        "SELECT ST_SRID(ST_GeomFromText('POINT(1 2)', 4326))",
    );
    assert_eq!(rows, vec![vec![Value::Int64(4326)]]);
    let error = session
        .execute(
            "SELECT ST_SRID(ST_SetSRID(ST_GeomFromText('POINT(1 2)'), 4326))",
            &[],
        )
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&error), 1305);
    assert!(
        error.to_string().contains("FUNCTION") && error.to_string().contains("ST_SetSRID"),
        "{error}"
    );
    session
        .execute("CREATE TABLE sp_geom (id INT, g GEOMETRY)", &[])
        .unwrap();
    let rows = rows_of(&mut session, "SELECT COUNT(*) FROM sp_geom");
    assert_eq!(rows, vec![vec![Value::Int64(0)]]);
    session
        .execute("CREATE TABLE sp_point (g POINT)", &[])
        .unwrap();
    session
        .execute(
            "INSERT INTO sp_point VALUES (ST_GeomFromText('POINT(1 2)'))",
            &[],
        )
        .unwrap();
    let rows = rows_of(
        &mut session,
        "SELECT ST_AsText(g), ST_X(g), ST_Y(g), HEX(ST_AsBinary(g)) FROM sp_point",
    );
    assert_eq!(
        rows,
        vec![vec![
            Value::Varchar("POINT(1 2)".into()),
            Value::Float64(1.0),
            Value::Float64(2.0),
            Value::Varchar("0101000000000000000000F03F0000000000000040".into()),
        ]]
    );
}

#[test]
fn mysql_ctas_copies_key_implied_not_null() {
    let mut session = Engine::in_memory().unwrap().session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE m_src (a INT PRIMARY KEY, b INT NOT NULL, c INT)",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE TABLE m_copy AS SELECT * FROM m_src", &[])
        .unwrap();
    let rows = rows_of(
        &mut session,
        "SELECT COLUMN_NAME, IS_NULLABLE FROM information_schema.columns \
         WHERE table_name = 'm_copy' ORDER BY ordinal_position",
    );
    assert_eq!(
        rows,
        vec![
            vec![Value::Varchar("a".into()), Value::Varchar("NO".into())],
            vec![Value::Varchar("b".into()), Value::Varchar("NO".into())],
            vec![Value::Varchar("c".into()), Value::Varchar("YES".into())],
        ]
    );
}

#[test]
fn unsupported_fixed_partition_syntax_fails_instead_of_being_ignored() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE fp_range (id INT) PARTITION BY RANGE (id) (PARTITION p0 VALUES LESS THAN (10))",
        "CREATE TABLE fp_list (id INT) PARTITION BY LIST COLUMNS (id) (PARTITION p0 VALUES IN (1))",
        "CREATE TABLE fp_hash (id INT) PARTITION BY HASH(id) PARTITIONS 2",
        "CREATE TABLE fp_key (id INT PRIMARY KEY) PARTITION BY KEY() PARTITIONS 2",
    ] {
        let result = mysql.execute(sql, &[]);
        assert!(
            result.is_err(),
            "unsupported fixed partition DDL must not be silently ignored: {sql}"
        );
    }
}

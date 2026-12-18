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

fn explain_of(session: &mut Session, sql: &str) -> String {
    match &rows_of(session, sql)[0][0] {
        Value::Varchar(plan) => plan.clone(),
        other => panic!("explain output was {other:?}"),
    }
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

fn explain_plan(session: &mut Session, sql: &str) -> String {
    let result = rows_of(session, &format!("EXPLAIN {sql}"));
    match &result[0][0] {
        Value::Varchar(text) => text.clone(),
        other => panic!("explain output was {other:?}"),
    }
}

fn assert_partition_choice(plan: &str, partition: &str, total: usize) {
    let needle = format!("selected_partitions=1 total_partitions={total} partitions={partition}");
    assert!(
        plan.contains(&needle),
        "expected {needle} in partition plan:\n{plan}"
    );
}

#[test]
<<<<<<< HEAD
fn fixed_range_columns_route_tuples_and_updates_move_rows() {
    let mut session = Engine::in_memory().unwrap().session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE fp_rc (a INT, b INT) \
             PARTITION BY RANGE COLUMNS(a, b) (\
               PARTITION p0 VALUES LESS THAN (10, 10), \
               PARTITION p1 VALUES LESS THAN (10, 20)\
             )",
            &[],
        )
        .unwrap();
    for values in ["(1, 1)", "(9, 999)", "(10, 9)", "(10, 10)"] {
        session
            .execute(&format!("INSERT INTO fp_rc VALUES {values}"), &[])
            .unwrap();
    }
    // Tuple comparison is lexicographic: the first row above is in p0 despite
    // its large second component, while (10,10) reaches p1. Equal to the last
    // upper bound is outside the table because there is no MAXVALUE partition.
    let error = session
        .execute("INSERT INTO fp_rc VALUES (10, 20)", &[])
        .unwrap_err();
    assert!(
        error.to_string().contains("Table has no partition for value"),
        "{error}"
    );

    let plan = explain_of(
        &mut session,
        "EXPLAIN SELECT b FROM fp_rc WHERE fp_rc.a = 10 AND fp_rc.b = 10",
    );
    assert!(
        plan.contains("selected_partitions=1 total_partitions=2 partitions=p1"),
        "{plan}"
    );
    assert_eq!(
        rows_of(&mut session, "SELECT b FROM fp_rc WHERE fp_rc.a = 10 AND fp_rc.b = 10"),
        vec![vec![Value::Int64(10)]]
    );

    // Updating a partition-key component physically moves the row: the later
    // equality lookup prunes to p0, so a row left behind in p1 would vanish.
    session
        .execute("UPDATE fp_rc SET b = 5 WHERE fp_rc.a = 10 AND fp_rc.b = 10", &[])
        .unwrap();
    assert_eq!(
        rows_of(&mut session, "SELECT b FROM fp_rc WHERE fp_rc.a = 10 AND fp_rc.b = 5"),
        vec![vec![Value::Int64(5)]]
    );
    let moved = explain_of(
        &mut session,
        "EXPLAIN SELECT b FROM fp_rc WHERE fp_rc.a = 10 AND fp_rc.b = 5",
    );
    assert!(
        moved.contains("selected_partitions=1 total_partitions=2 partitions=p0"),
        "{moved}"
    );
    assert_eq!(
        rows_of(&mut session, "SELECT COUNT(*) FROM fp_rc"),
        vec![vec![Value::Int64(4)]]
=======
fn mysql_range_partitions_route_update_prune_and_render_metadata() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE fp_range (id INT, payload VARCHAR(20)) \
             PARTITION BY RANGE (id) (\
               PARTITION p0 VALUES LESS THAN (10), \
               PARTITION p1 VALUES LESS THAN (20), \
               PARTITION pm VALUES LESS THAN MAXVALUE)",
            &[],
        )
        .unwrap();
    for sql in [
        "INSERT INTO fp_range VALUES (5, 'low')",
        "INSERT INTO fp_range VALUES (15, 'middle')",
        "INSERT INTO fp_range VALUES (25, 'high')",
        "INSERT INTO fp_range VALUES (NULL, 'null low')",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    assert_eq!(
        rows_of(&mut session, "SELECT COUNT(*) FROM fp_range"),
        vec![vec![Value::Int64(4)]]
    );
    for (key, partition) in [(5, "p0"), (15, "p1"), (25, "pm")] {
        let plan = explain_plan(
            &mut session,
            &format!("SELECT payload FROM fp_range WHERE id = {key}"),
        );
        assert_partition_choice(&plan, partition, 3);
    }

    session
        .execute("UPDATE fp_range SET id = 15 WHERE payload = 'low'", &[])
        .unwrap();
    assert_eq!(
        rows_of(&mut session, "SELECT COUNT(*) FROM fp_range WHERE id = 15"),
        vec![vec![Value::Int64(2)]]
    );
    let plan = explain_plan(
        &mut session,
        "SELECT payload FROM fp_range WHERE id = 15",
    );
    assert_partition_choice(&plan, "p1", 3);

    assert_eq!(
        rows_of(
            &mut session,
            "SELECT partition_name, partition_ordinal_position, partition_method, \
                    partition_expression, partition_description \
             FROM information_schema.partitions WHERE table_name = 'fp_range' \
             ORDER BY partition_ordinal_position",
        ),
        vec![
            vec![
                Value::Varchar("p0".into()),
                Value::Int64(1),
                Value::Varchar("RANGE".into()),
                Value::Varchar("`id`".into()),
                Value::Varchar("10".into()),
            ],
            vec![
                Value::Varchar("p1".into()),
                Value::Int64(2),
                Value::Varchar("RANGE".into()),
                Value::Varchar("`id`".into()),
                Value::Varchar("20".into()),
            ],
            vec![
                Value::Varchar("pm".into()),
                Value::Int64(3),
                Value::Varchar("RANGE".into()),
                Value::Varchar("`id`".into()),
                Value::Varchar("MAXVALUE".into()),
            ],
        ]
    );

    let show = rows_of(&mut session, "SHOW CREATE TABLE fp_range");
    let Value::Varchar(ddl) = &show[0][1] else {
        panic!("SHOW CREATE ddl was {:?}", show[0]);
    };
    assert!(
        ddl.contains("PARTITION BY RANGE (id)")
            && ddl.contains("PARTITION p0 VALUES LESS THAN (10) ENGINE = InnoDB"),
        "SHOW CREATE did not preserve the partition clause:\n{ddl}"
>>>>>>> 30e4106f
    );
}

#[test]
<<<<<<< HEAD
fn fixed_list_columns_accept_null_and_reject_duplicate_or_missing_values() {
    let mut session = Engine::in_memory().unwrap().session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE fp_list (a INT, b INT) \
             PARTITION BY LIST COLUMNS(a, b) (\
               PARTITION p0 VALUES IN ((1, 1), (NULL, 2)), \
               PARTITION p1 VALUES IN ((3, 3))\
             )",
=======
fn mysql_range_null_routes_low_and_missing_high_is_error_1526() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE fp_finite (id INT, payload VARCHAR(10)) \
             PARTITION BY RANGE (id) (PARTITION p0 VALUES LESS THAN (10))",
>>>>>>> 30e4106f
            &[],
        )
        .unwrap();
    session
<<<<<<< HEAD
        .execute("INSERT INTO fp_list VALUES (NULL, 2)", &[])
        .unwrap();
    session
        .execute("INSERT INTO fp_list VALUES (3, 3)", &[])
        .unwrap();
    assert_eq!(
        rows_of(&mut session, "SELECT COUNT(*) FROM fp_list WHERE b = 2"),
        vec![vec![Value::Int64(1)]]
    );
    for values in ["(NULL, 3)", "(2, 2)"] {
        let error = session
            .execute(&format!("INSERT INTO fp_list VALUES {values}"), &[])
            .unwrap_err();
        assert!(
            error.to_string().contains("Table has no partition for value"),
            "{values}: {error}"
        );
    }

    for (name, sql) in [
        (
            "same partition",
            "CREATE TABLE fp_list_dup1 (a INT) PARTITION BY LIST COLUMNS(a) \
             (PARTITION p0 VALUES IN (1, 1))",
        ),
        (
            "different partitions",
            "CREATE TABLE fp_list_dup2 (a INT) PARTITION BY LIST COLUMNS(a) \
             (PARTITION p0 VALUES IN (1), PARTITION p1 VALUES IN (1))",
        ),
    ] {
        let error = session.execute(sql, &[]).unwrap_err();
        assert!(
            error.to_string().contains("specified twice"),
            "{name}: {error}"
        );
    }
}

#[test]
fn fixed_hash_and_key_route_rows_and_prune_equality_scans() {
    let mut session = Engine::in_memory().unwrap().session(SessionConfig::mysql());
    session
        .execute("CREATE TABLE fp_hash (id INT, v INT) PARTITION BY HASH(id) PARTITIONS 4", &[])
        .unwrap();
    session
        .execute(
            "CREATE TABLE fp_key (id INT NOT NULL PRIMARY KEY, v INT) \
             PARTITION BY KEY() PARTITIONS 4",
            &[],
        )
        .unwrap();
    for id in 0..12 {
        session
            .execute(&format!("INSERT INTO fp_hash VALUES ({id}, {id})"), &[])
            .unwrap();
        session
            .execute(&format!("INSERT INTO fp_key VALUES ({id}, {id})"), &[])
            .unwrap();
    }
    for table in ["fp_hash", "fp_key"] {
        assert_eq!(
            rows_of(&mut session, &format!("SELECT v FROM {table} WHERE {table}.id = 7")),
            vec![vec![Value::Int64(7)]]
        );
        let plan = explain_of(
            &mut session,
            &format!("EXPLAIN SELECT v FROM {table} WHERE {table}.id = 7"),
        );
        assert!(
            plan.contains("selected_partitions=1 total_partitions=4"),
            "{table}: {plan}"
        );
    }

    session
        .execute("CREATE TABLE fp_linear (id INT) PARTITION BY LINEAR HASH(id) PARTITIONS 2", &[])
        .unwrap();
    session
        .execute("INSERT INTO fp_linear VALUES (1)", &[])
        .unwrap();
    assert_eq!(
        rows_of(&mut session, "SELECT id FROM fp_linear WHERE id = 1"),
        vec![vec![Value::Int64(1)]]
    );
}

#[test]
fn fixed_partition_metadata_and_show_create_are_rendered() {
    let mut session = Engine::in_memory().unwrap().session(SessionConfig::mysql());
    session
        .execute("CREATE TABLE fp_plain (id INT)", &[])
        .unwrap();
    session
        .execute(
            "CREATE TABLE fp_meta (d DATE, id INT) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 \
             PARTITION BY RANGE COLUMNS(d, id) (\
               PARTITION p0 VALUES LESS THAN ('2020-01-01', 10), \
               PARTITION pmax VALUES LESS THAN (MAXVALUE, MAXVALUE)\
             )",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE fp_kmeta (id INT NOT NULL PRIMARY KEY) \
             PARTITION BY KEY() PARTITIONS 2",
            &[],
        )
        .unwrap();

    let plain = rows_of(
        &mut session,
        "SELECT TABLE_CATALOG, TABLE_SCHEMA, TABLE_NAME, PARTITION_NAME, \
         PARTITION_ORDINAL_POSITION, PARTITION_METHOD, PARTITION_EXPRESSION, PARTITION_DESCRIPTION \
         FROM information_schema.PARTITIONS WHERE TABLE_NAME = 'fp_plain'",
    );
    assert_eq!(
        plain,
        vec![vec![
            Value::Varchar("def".into()),
            Value::Varchar("default".into()),
            Value::Varchar("fp_plain".into()),
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
        ]]
    );

    let rows = rows_of(
        &mut session,
        "SELECT PARTITION_NAME, PARTITION_ORDINAL_POSITION, PARTITION_METHOD, \
         PARTITION_EXPRESSION, PARTITION_DESCRIPTION \
         FROM information_schema.PARTITIONS WHERE TABLE_NAME = 'fp_meta' \
         ORDER BY PARTITION_ORDINAL_POSITION",
    );
    assert_eq!(
        rows,
        vec![
            vec![
                Value::Varchar("p0".into()),
                Value::Int64(1),
                Value::Varchar("RANGE COLUMNS".into()),
                Value::Varchar("`d`,`id`".into()),
                Value::Varchar("'2020-01-01',10".into()),
            ],
            vec![
                Value::Varchar("pmax".into()),
                Value::Int64(2),
                Value::Varchar("RANGE COLUMNS".into()),
                Value::Varchar("`d`,`id`".into()),
                Value::Varchar("MAXVALUE,MAXVALUE".into()),
            ],
        ]
    );

    let key_rows = rows_of(
        &mut session,
        "SELECT PARTITION_METHOD, PARTITION_EXPRESSION, PARTITION_DESCRIPTION \
         FROM information_schema.PARTITIONS WHERE TABLE_NAME = 'fp_kmeta' \
         ORDER BY PARTITION_ORDINAL_POSITION",
    );
    assert_eq!(
        key_rows,
        vec![
            vec![Value::Varchar("KEY".into()), Value::Null, Value::Null],
            vec![Value::Varchar("KEY".into()), Value::Null, Value::Null],
        ]
    );

    let shown = rows_of(&mut session, "SHOW CREATE TABLE fp_meta");
    let Value::Varchar(ddl) = &shown[0][1] else {
        panic!("SHOW CREATE TABLE returned {shown:?}");
    };
    let expected = "/*!50100 PARTITION BY RANGE COLUMNS(d,id)\n\
        (PARTITION p0 VALUES LESS THAN ('2020-01-01',10) ENGINE = InnoDB,\n \
        PARTITION pmax VALUES LESS THAN (MAXVALUE,MAXVALUE) ENGINE = InnoDB) */";
    assert!(ddl.contains(expected), "{ddl}\nmissing {expected}");
    assert!(
        ddl.find("ENGINE=InnoDB").unwrap() < ddl.find("/*!50100 PARTITION BY").unwrap(),
        "partition clause must follow table options: {ddl}"
    );

    let shown_key = rows_of(&mut session, "SHOW CREATE TABLE fp_kmeta");
    let Value::Varchar(key_ddl) = &shown_key[0][1] else {
        panic!("SHOW CREATE TABLE returned {shown_key:?}");
    };
    assert!(
        key_ddl.contains("/*!50100 PARTITION BY KEY ()\nPARTITIONS 2 */"),
        "{key_ddl}"
    );
}

#[test]
fn temporal_range_key_partitions_nulls_and_bounds() {
    let mut session = Engine::in_memory().unwrap().session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE fp_temporal (purchased DATE) \
             PARTITION BY RANGE (YEAR(purchased)) (\
               PARTITION p0 VALUES LESS THAN (1990), \
               PARTITION p1 VALUES LESS THAN (2000)\
             )",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO fp_temporal VALUES ('1989-12-31')", &[])
        .unwrap();
    session
        .execute("INSERT INTO fp_temporal VALUES ('1990-01-01')", &[])
        .unwrap();
    // YEAR(NULL) is NULL and MySQL ranges place NULL below every finite bound.
    session
        .execute("INSERT INTO fp_temporal VALUES (NULL)", &[])
        .unwrap();
    let error = session
        .execute("INSERT INTO fp_temporal VALUES ('2000-01-01')", &[])
        .unwrap_err();
    assert!(
        error.to_string().contains("Table has no partition for value"),
        "{error}"
    );
    assert_eq!(
        rows_of(&mut session, "SELECT COUNT(*) FROM fp_temporal"),
        vec![vec![Value::Int64(3)]]
    );

    let metadata = rows_of(
        &mut session,
        "SELECT DISTINCT PARTITION_EXPRESSION, PARTITION_DESCRIPTION \
         FROM information_schema.PARTITIONS WHERE TABLE_NAME = 'fp_temporal' \
         ORDER BY PARTITION_DESCRIPTION",
    );
    assert_eq!(
        metadata,
        vec![
            vec![
                Value::Varchar("year(`purchased`)".into()),
                Value::Varchar("1990".into()),
            ],
            vec![
                Value::Varchar("year(`purchased`)".into()),
                Value::Varchar("2000".into()),
            ],
        ]
    );
    let shown = rows_of(&mut session, "SHOW CREATE TABLE fp_temporal");
    let Value::Varchar(ddl) = &shown[0][1] else {
        panic!("SHOW CREATE TABLE returned {shown:?}");
    };
    assert!(
        ddl.to_ascii_lowercase()
            .contains("partition by range (year(purchased))"),
        "{ddl}"
    );
}

#[test]
fn fixed_partition_validation_errors_are_explicit() {
    let mut session = Engine::in_memory().unwrap().session(SessionConfig::mysql());
    for (sql, expected) in [
        (
            "CREATE TABLE fp_bad_max (id INT) PARTITION BY RANGE (id) \
             (PARTITION p0 VALUES LESS THAN MAXVALUE, PARTITION p1 VALUES LESS THAN (20))",
            "MAXVALUE is allowed only",
        ),
        (
            "CREATE TABLE fp_bad_order (id INT) PARTITION BY RANGE (id) \
             (PARTITION p0 VALUES LESS THAN (20), PARTITION p1 VALUES LESS THAN (10))",
            "higher than that of the last partition",
        ),
        (
            "CREATE TABLE fp_bad_count (id INT) PARTITION BY HASH(id) PARTITIONS 3 \
             (PARTITION p0, PARTITION p1)",
            "count does not match",
        ),
        (
            "CREATE TABLE fp_bad_dup_column (id INT) PARTITION BY RANGE COLUMNS(id, id) \
             (PARTITION p0 VALUES LESS THAN (1, 1))",
            "duplicate partitioning column",
        ),
        (
            "CREATE TABLE fp_bad_unique (id INT PRIMARY KEY, p INT) \
             PARTITION BY HASH(p) PARTITIONS 2",
            "does not include partitioning column",
        ),
        (
            "CREATE TABLE fp_bad_key (id INT) PARTITION BY KEY() PARTITIONS 2",
            "requires a declared primary key",
        ),
        (
            "CREATE TABLE fp_bad_expr (id INT) PARTITION BY RANGE(id + 1) \
             (PARTITION p0 VALUES LESS THAN (10))",
            "partition key expressions",
        ),
        (
            "CREATE TABLE fp_bad_sub (id INT) PARTITION BY HASH(id) SUBPARTITION BY HASH(id)",
            "subpartitioning is not supported",
        ),
    ] {
        let error = session.execute(sql, &[]).unwrap_err();
        assert!(
            error.to_string().contains(expected),
            "{sql}\nexpected `{expected}`, got {error}"
        );
    }
}

#[test]
fn fixed_partitions_survive_close_and_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("partitioned-db");
    {
        let engine = Engine::open(&dir).unwrap();
        let mut session = engine.session(SessionConfig::mysql());
        session
            .execute(
                "CREATE TABLE fp_persist (id INT) PARTITION BY RANGE (id) \
                 (PARTITION p0 VALUES LESS THAN (10), PARTITION p1 VALUES LESS THAN (20))",
                &[],
            )
            .unwrap();
        session
            .execute("INSERT INTO fp_persist VALUES (5), (15)", &[])
            .unwrap();
        session.commit().unwrap();
    }
    {
        let engine = Engine::open(&dir).unwrap();
        let mut session = engine.session(SessionConfig::mysql());
        assert_eq!(
            rows_of(&mut session, "SELECT id FROM fp_persist ORDER BY id"),
            vec![vec![Value::Int64(5)], vec![Value::Int64(15)]]
        );
        assert_eq!(
            rows_of(
                &mut session,
                "SELECT COUNT(*) FROM information_schema.PARTITIONS \
                 WHERE TABLE_NAME = 'fp_persist' AND PARTITION_NAME IS NOT NULL",
            ),
            vec![vec![Value::Int64(2)]]
        );
        let shown = rows_of(&mut session, "SHOW CREATE TABLE fp_persist");
        let Value::Varchar(ddl) = &shown[0][1] else {
            panic!("SHOW CREATE TABLE returned {shown:?}");
        };
        assert!(
            ddl.contains("/*!50100 PARTITION BY RANGE (id)"),
            "{ddl}"
=======
        .execute("INSERT INTO fp_finite VALUES (NULL, 'null low')", &[])
        .unwrap();
    assert_eq!(
        rows_of(&mut session, "SELECT COUNT(*) FROM fp_finite"),
        vec![vec![Value::Int64(1)]]
    );
    for sql in [
        "INSERT INTO fp_finite VALUES (10, 'out')",
        "UPDATE fp_finite SET id = 10 WHERE payload = 'null low'",
    ] {
        let error = session.execute(sql, &[]).unwrap_err();
        assert_eq!(trixdb_sql::mysql::code(&error), 1526, "{sql}: {error:?}");
    }
}

#[test]
fn mysql_list_columns_route_and_render_tuple_metadata() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE fp_list (a INT, b INT, payload VARCHAR(10)) \
             PARTITION BY LIST COLUMNS(a, b) (\
               PARTITION pxy VALUES IN ((1, 2), (NULL, 3)), \
               PARTITION pz VALUES IN ((4, 5)))",
            &[],
        )
        .unwrap();
    for sql in [
        "INSERT INTO fp_list VALUES (1, 2, 'xy')",
        "INSERT INTO fp_list VALUES (NULL, 3, 'null xy')",
        "INSERT INTO fp_list VALUES (4, 5, 'z')",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    let error = session
        .execute("INSERT INTO fp_list VALUES (9, 9, 'missing')", &[])
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&error), 1526);

    let plan = explain_plan(
        &mut session,
        "SELECT payload FROM fp_list WHERE a = 1 AND b = 2",
    );
    assert_partition_choice(&plan, "pxy", 2);
    let plan = explain_plan(
        &mut session,
        "SELECT payload FROM fp_list WHERE a = 4 AND b = 5",
    );
    assert_partition_choice(&plan, "pz", 2);
    assert_eq!(
        rows_of(
            &mut session,
            "SELECT partition_name, partition_method, partition_expression, partition_description \
             FROM information_schema.partitions WHERE table_name = 'fp_list' \
             ORDER BY partition_ordinal_position",
        ),
        vec![
            vec![
                Value::Varchar("pxy".into()),
                Value::Varchar("LIST COLUMNS".into()),
                Value::Varchar("`a`,`b`".into()),
                Value::Varchar("(1,2),(NULL,3)".into()),
            ],
            vec![
                Value::Varchar("pz".into()),
                Value::Varchar("LIST COLUMNS".into()),
                Value::Varchar("`a`,`b`".into()),
                Value::Varchar("(4,5)".into()),
            ],
        ]
    );
}

#[test]
fn mysql_hash_and_key_partitions_route_prune_and_survive_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("mysql-fixed-partitions");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session(SessionConfig::mysql());
        session
            .execute(
                "CREATE TABLE fp_hash (id INT, payload VARCHAR(10)) \
                 PARTITION BY HASH(id) PARTITIONS 4",
                &[],
            )
            .unwrap();
        session
            .execute(
                "CREATE TABLE fp_key (id INT PRIMARY KEY, payload VARCHAR(10)) \
                 PARTITION BY KEY() PARTITIONS 2",
                &[],
            )
            .unwrap();
        for id in 0..8 {
            session
                .execute(&format!("INSERT INTO fp_hash VALUES ({id}, 'h{id}')"), &[])
                .unwrap();
            session
                .execute(&format!("INSERT INTO fp_key VALUES ({id}, 'k{id}')"), &[])
                .unwrap();
        }
        session.commit().unwrap();
    }

    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    assert_eq!(
        rows_of(&mut session, "SELECT COUNT(*) FROM fp_hash"),
        vec![vec![Value::Int64(8)]]
    );
    assert_eq!(
        rows_of(&mut session, "SELECT COUNT(*) FROM fp_key"),
        vec![vec![Value::Int64(8)]]
    );
    let plan = explain_plan(
        &mut session,
        "SELECT payload FROM fp_hash WHERE id = 2",
    );
    assert!(
        plan.contains("selected_partitions=1 total_partitions=4 partitions=p"),
        "complete hash equality key must select one generated partition:\n{plan}"
    );
    let plan = explain_plan(&mut session, "SELECT payload FROM fp_key WHERE id = 2");
    assert!(
        plan.contains("selected_partitions=1 total_partitions=2 partitions=p"),
        "complete key equality must select one generated partition:\n{plan}"
    );
    assert_eq!(
        rows_of(
            &mut session,
            "SELECT partition_name, partition_method, partition_expression, partition_description \
             FROM information_schema.partitions WHERE table_name = 'fp_hash' \
             ORDER BY partition_ordinal_position",
        ),
        vec![
            vec![
                Value::Varchar("p0".into()),
                Value::Varchar("HASH".into()),
                Value::Varchar("`id`".into()),
                Value::Null,
            ],
            vec![
                Value::Varchar("p1".into()),
                Value::Varchar("HASH".into()),
                Value::Varchar("`id`".into()),
                Value::Null,
            ],
            vec![
                Value::Varchar("p2".into()),
                Value::Varchar("HASH".into()),
                Value::Varchar("`id`".into()),
                Value::Null,
            ],
            vec![
                Value::Varchar("p3".into()),
                Value::Varchar("HASH".into()),
                Value::Varchar("`id`".into()),
                Value::Null,
            ],
        ]
    );
}

#[test]
fn mysql_information_schema_partitions_has_null_row_for_unpartitioned_tables() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("CREATE TABLE fp_plain (id INT)", &[])
        .unwrap();
    assert_eq!(
        rows_of(
            &mut session,
            "SELECT partition_name, partition_ordinal_position, partition_method, \
                    partition_expression, partition_description \
             FROM information_schema.partitions WHERE table_name = 'fp_plain'",
        ),
        vec![vec![
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
        ]]
    );
}

#[test]
fn mysql_unsupported_partition_syntax_still_fails_explicitly() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE fp_expr (id INT) PARTITION BY RANGE (id + 1) (PARTITION p0 VALUES LESS THAN (10))",
        "CREATE TABLE fp_sub (id INT) PARTITION BY HASH(id) SUBPARTITION BY HASH(id)",
        "CREATE TABLE fp_alg (id INT PRIMARY KEY) PARTITION BY KEY ALGORITHM = 2 PARTITIONS 2",
    ] {
        let result = mysql.execute(sql, &[]);
        assert!(
            result.is_err(),
            "unsupported partition DDL must not be silently ignored: {sql}"
>>>>>>> 30e4106f
        );
    }
}

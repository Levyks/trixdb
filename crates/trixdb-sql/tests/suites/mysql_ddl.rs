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

use super::*;

fn round_trip(sql: &str) -> Definition {
    let written = definition(sql, SqlModes::DEFAULT).unwrap().unwrap();
    let definer = written.definer.clone().unwrap_or(Account {
        user: "app".into(),
        host: "%".into(),
    });
    let Header::Routine {
        characteristics, ..
    } = &written.header
    else {
        panic!("expected a routine");
    };
    let text = written.routine_text(&definer, characteristics);
    let read = definition(&text, SqlModes::DEFAULT)
        .unwrap()
        .unwrap_or_else(|| panic!("{text}"));
    assert_eq!(read.definer, Some(definer), "{text}");
    assert_eq!(read.body, written.body);
    read
}

#[test]
fn the_kept_text_of_a_routine_reads_back() {
    let read = round_trip(
        "CREATE PROCEDURE p(IN x INT, OUT `y z` DECIMAL(10,2)) COMMENT 'it''s' BEGIN SELECT x; END",
    );
    assert_eq!(read.own_name(), "p");
    round_trip("CREATE DEFINER='a b'@'10.0.%' FUNCTION f() RETURNS INT DETERMINISTIC RETURN 1;");
    round_trip("CREATE DEFINER=root@localhost FUNCTION f() RETURNS VARCHAR(5) NO SQL RETURN 'x'");
}

#[test]
fn other_statements_are_not_definitions() {
    for sql in [
        "CREATE TABLE t (a INT)",
        "SELECT 1",
        "CREATE TRIGGERS",
        "ALTER TABLE t ADD b INT",
    ] {
        assert!(
            definition(sql, SqlModes::DEFAULT).unwrap().is_none(),
            "{sql}"
        );
        assert!(!is_definition(sql), "{sql}");
    }
}

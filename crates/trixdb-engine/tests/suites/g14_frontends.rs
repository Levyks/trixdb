//! Each frontend classifies and parses its own statements (G14.B). Unrun.

use trixdb_core::Dialect;
use trixdb_engine::parser::{StatementExtension, parse_statement};

#[test]
fn oracle_extensions_are_classified_by_their_frontend() {
    let parsed = parse_statement(
        "INSERT ALL INTO a VALUES (:1) INTO b VALUES (seq.NEXTVAL) SELECT 1 FROM dual",
        Dialect::Oracle,
    )
    .unwrap();
    assert!(matches!(
        parsed.extension.as_deref(),
        Some(StatementExtension::InsertAll)
    ));
    assert!(parsed.is_dml() && !parsed.is_ddl());
    assert!(parsed.effects().allocates_sequence);
    assert_eq!(parsed.bind_layout.arity, 1);

    let alter = parse_statement("ALTER SESSION SET CURRENT_SCHEMA = s", Dialect::Oracle).unwrap();
    assert!(alter.is_session_state() && alter.is_read_only());
}

#[test]
fn oracle_only_grammar_is_refused_by_the_mysql_frontend() {
    for sql in [
        "INSERT ALL INTO a VALUES (1) SELECT 1 FROM dual",
        "ALTER SESSION SET CURRENT_SCHEMA = s",
        "COMMENT ON TABLE t IS 'x'",
    ] {
        assert!(parse_statement(sql, Dialect::MySql).is_err(), "{sql}");
    }
}

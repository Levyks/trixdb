//! SQL statement splitting, sqlparser integration, and Oracle clause extensions.

use std::sync::Arc;

use sqlparser::ast::Statement;
use trixdb_core::DbError;

use trixdb_catalog::{CatalogState, DefinitionKey, ViewDef};
use trixdb_core::Dialect;
use trixdb_core::sqltext::skip_leading_comments;
use trixdb_dialect_oracle::partition::PartitionClause;
pub use trixdb_dialect_oracle::statement::StatementExtension;
use trixdb_frontend_support::bind::BindLayout;
use trixdb_frontend_support::classify::{Classification, Effects};

#[derive(Debug, Clone)]
pub struct ParsedStatement {
    pub statement: Statement,
    pub partition_clause: Option<PartitionClause>,
    /// Immutable original source text as sent (after leading comments), never
    /// rewritten or reconstructed from a formatted AST (G14.C).
    pub original_sql: Arc<str>,
    /// Lexical bind-slot assignment fixed at parse time. Every placeholder
    /// occurrence in `statement` is an internal occurrence token resolvable
    /// through this layout; slots can never depend on visitation order.
    pub bind_layout: BindLayout,
    /// Set for the account and session statements sqlparser cannot read;
    /// `statement` is then a placeholder that nothing executes.
    pub account: Option<Box<trixdb_dialect_oracle::account::AccountStatement>>,
    /// Seconds specified in Oracle `FOR UPDATE ... WAIT <n>`.
    pub for_update_wait: Option<u64>,
    /// Set for Oracle statements sqlparser cannot represent; `statement` is
    /// then a placeholder that nothing executes.
    pub extension: Option<Box<StatementExtension>>,
    /// Oracle `CREATE TABLE` clauses the sqlparser AST has no place for.
    pub create_hints: trixdb_dialect_oracle::ddl::OracleCreateHints,
    /// What the statement is, classified once by its frontend.
    class: Classification,
    /// The compiled form of an `UPDATE` or `DELETE`, built on first execution.
    pub(crate) write_program: trixdb_frontend_support::ProgramCache,
}

/// The parsed query of a stored view.
pub(crate) fn view_statement(
    catalog: &CatalogState,
    view: &ViewDef,
) -> Result<Arc<ParsedStatement>, DbError> {
    let key = DefinitionKey::View {
        id: view.id,
        version: view.definition_version,
    };
    catalog.definitions().get_or_try_init(key, || {
        parse_statement(&view.query_sql, view.creation.dialect)
    })
}

impl ParsedStatement {
    pub fn is_ddl(&self) -> bool {
        self.class.ddl
    }

    /// Whether the statement controls transaction boundaries (`COMMIT`, `ROLLBACK`,
    /// `START TRANSACTION`, `SET TRANSACTION`, `SAVEPOINT`, `RELEASE SAVEPOINT`).
    pub fn is_tx_control(&self) -> bool {
        self.class.tx_control
    }

    /// Whether the statement mutates session-wide state (`USE`, `SET autocommit`, `ALTER SESSION`).
    pub fn is_session_state(&self) -> bool {
        self.class.session_state
    }

    /// Whether the statement asks for the rows it writes.
    pub fn has_returning(&self) -> bool {
        self.class.returning
    }

    /// Whether the statement reports a row count.
    pub fn is_dml(&self) -> bool {
        self.class.dml
    }

    /// What the statement can do: reads, writes, definition changes, sequence
    /// allocation, row locks and code it may run. Computed once.
    pub fn effects(&self) -> Effects {
        self.class.effects
    }

    /// Whether a read-only session may run the statement.
    pub fn is_read_only(&self) -> bool {
        !self.class.effects.refused_by_read_only_session()
    }

    /// A statement a session command builds itself instead of parsing text.
    pub(crate) fn synthetic(statement: Statement, sql: &str) -> Self {
        Self {
            class: Classification::of(&statement),
            statement,
            partition_clause: None,
            original_sql: Arc::from(sql),
            bind_layout: BindLayout::default(),
            account: None,
            for_update_wait: None,
            extension: None,
            create_hints: Default::default(),
            write_program: Default::default(),
        }
    }
}

/// Compile one statement's text with the frontend of `dialect` (G14.B). The
/// closed dispatch happens once, here.
pub fn parse_statement(sql: &str, dialect: Dialect) -> Result<ParsedStatement, DbError> {
    let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Parse);
    let sql = skip_leading_comments(sql);
    let original_sql: Arc<str> = Arc::from(sql);
    Ok(match crate::dialect::Frontend::for_dialect(dialect) {
        crate::dialect::Frontend::Oracle(_) => {
            let parsed = trixdb_dialect_oracle::statement::parse(sql)?;
            ParsedStatement {
                statement: parsed.statement,
                partition_clause: parsed.partition_clause,
                original_sql,
                bind_layout: parsed.bind_layout,
                account: parsed.account,
                for_update_wait: parsed.for_update_wait,
                extension: parsed.extension,
                create_hints: parsed.create_hints,
                class: parsed.class,
                write_program: Default::default(),
            }
        }
        crate::dialect::Frontend::MySql(_) => {
            let parsed = trixdb_dialect_mysql::statement::parse(sql)?;
            ParsedStatement {
                statement: parsed.statement,
                partition_clause: None,
                original_sql,
                bind_layout: parsed.bind_layout,
                account: None,
                for_update_wait: None,
                extension: None,
                create_hints: Default::default(),
                class: parsed.class,
                write_program: Default::default(),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_core::Dialect;

    #[test]
    fn client_text_cannot_spell_a_grammar_marker() {
        for sql in [
            "SELECT 1 AS \"TRIXDB$ROUTINE\" FROM dual",
            "SELECT x FROM t ORDER BY \"TRIXDB$SIBLINGS\", x",
            "SELECT CAST(x AS TRIX$IDS) FROM t",
            "SELECT JSON_VALUE(d, '$.a', 'TRIX$JSON:x') FROM t",
        ] {
            let error = parse_statement(sql, Dialect::Oracle).unwrap_err();
            assert!(error.to_string().contains("reserved"), "{sql}: {error}");
        }
        parse_statement(
            "SELECT 'TRIXDB$x' AS trixdb_note FROM dual",
            Dialect::Oracle,
        )
        .unwrap();
    }

    /// One lexical case: the statement text and, per bind occurrence in text
    /// order, the written placeholder and the slot it reads.
    fn lexical(sql: &str, dialect: Dialect, binds: &[(&str, u32)]) {
        let parsed = parse_statement(sql, dialect).unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert_eq!(&*parsed.original_sql, sql, "source is kept as written");
        let found: Vec<(&str, u32)> = parsed
            .bind_layout
            .occurrences
            .iter()
            .map(|o| (&sql[o.byte_start..o.byte_end], o.slot))
            .collect();
        assert_eq!(found, binds, "{sql}");
    }

    #[test]
    fn oracle_lexical_fixtures() {
        let o = Dialect::Oracle;
        // Comments hide placeholders and terminators.
        lexical("SELECT :a /* :b ; */ FROM dual -- :c", o, &[(":a", 0)]);
        // Doubled quotes and strings holding quote-like text.
        lexical(
            "SELECT 'it''s :x', 'say \"?\"', :x FROM dual",
            o,
            &[(":x", 0)],
        );
        // q-quotes with every delimiter shape, holding quotes and binds.
        lexical(
            "SELECT q'[a ' :b ;]', q'{''}', q'!x'!', :c FROM dual",
            o,
            &[(":c", 0)],
        );
        // Quoted identifiers are names, not text to scan.
        lexical("SELECT \"a :b\", :d FROM t", o, &[(":d", 0)]);
        // Byte spans after multi-byte characters.
        lexical("SELECT 'é€🚀', :n FROM dual", o, &[(":n", 0)]);
        // Repeated names share a slot; numbers are explicit positions.
        lexical(
            "SELECT :v, :w, :V FROM dual",
            o,
            &[(":v", 0), (":w", 1), (":V", 0)],
        );
        lexical(
            "SELECT :2, :1, :2 FROM dual",
            o,
            &[(":2", 1), (":1", 0), (":2", 1)],
        );
    }

    #[test]
    fn mysql_lexical_fixtures() {
        let m = Dialect::MySql;
        lexical("SELECT ? /* ? */ # ?\n, ? -- ?", m, &[("?", 0), ("?", 1)]);
        lexical("SELECT 'a\\'?b', \"?\", ?", m, &[("?", 0)]);
        lexical("SELECT `a?b`, ? FROM `t`", m, &[("?", 0)]);
        lexical("SELECT 'é€🚀', ?", m, &[("?", 0)]);
    }

    #[test]
    fn parse_statement_preserves_unicode_sql_text() {
        let sql = "select 'café 🚀 ' as txt from dual";
        let parsed = parse_statement(sql, Dialect::Oracle).unwrap();
        assert_eq!(&*parsed.original_sql, sql);
    }

    #[test]
    fn oracle_not_null_enable_parses_as_plain_not_null() {
        let parsed = parse_statement(
            "CREATE TABLE t (id NUMBER NOT NULL ENABLE, name VARCHAR2(30))",
            Dialect::Oracle,
        )
        .unwrap();
        let Statement::CreateTable(create) = &parsed.statement else {
            panic!("expected CREATE TABLE, got {:?}", parsed.statement);
        };
        let id = &create.columns[0];
        assert!(
            id.options
                .iter()
                .any(|o| matches!(o.option, sqlparser::ast::ColumnOption::NotNull))
        );
    }

    #[test]
    fn oracle_enable_validate_suffixes_blank_on_anchored_items() {
        for sql in [
            "CREATE TABLE t (id NUMBER PRIMARY KEY ENABLE)",
            "CREATE TABLE t (id NUMBER, CONSTRAINT pk_t PRIMARY KEY (id) ENABLE VALIDATE)",
            "CREATE TABLE t (id NUMBER UNIQUE ENABLE, c VARCHAR2(5) CHECK (c <> 'x') ENABLE)",
            "CREATE TABLE t (id NUMBER REFERENCES parent (id) ENABLE)",
            "ALTER TABLE t ADD CONSTRAINT ck_u UNIQUE (id) ENABLE",
        ] {
            parse_statement(sql, Dialect::Oracle).unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
    }

    #[test]
    fn oracle_enforcement_changing_states_parse_and_record_hints() {
        for (sql, name, kind, state) in [
            (
                "CREATE TABLE t (id NUMBER PRIMARY KEY DISABLE VALIDATE)",
                None,
                trixdb_dialect_oracle::ddl::OracleConstraintKind::PrimaryKey,
                trixdb_core::ConstraintState::DISABLED,
            ),
            (
                "CREATE TABLE t (id NUMBER, CONSTRAINT ck CHECK (id > 0) NOVALIDATE)",
                Some("CK"),
                trixdb_dialect_oracle::ddl::OracleConstraintKind::Check,
                trixdb_core::ConstraintState::ENABLED_NOT_VALIDATED,
            ),
        ] {
            let parsed =
                parse_statement(sql, Dialect::Oracle).unwrap_or_else(|e| panic!("{sql}: {e}"));
            let hint = parsed
                .create_hints
                .constraint_states
                .iter()
                .find(|h| h.kind == kind && h.name.as_deref() == name)
                .unwrap_or_else(|| panic!("{sql}: missing hint"));
            assert_eq!(hint.state, state, "{sql}");
        }
    }

    #[test]
    fn unnamed_not_null_disable_parses_as_no_constraint() {
        parse_statement(
            "CREATE TABLE t (id NUMBER NOT NULL DISABLE)",
            Dialect::Oracle,
        )
        .unwrap();
        // A named one still carries a state this engine cannot store.
        let err = parse_statement(
            "CREATE TABLE t (id NUMBER CONSTRAINT nn NOT NULL DISABLE)",
            Dialect::Oracle,
        )
        .unwrap_err();
        assert!(err.to_string().contains("DISABLE"), "{err}");
    }

    #[test]
    fn constraint_state_words_in_strings_and_quoted_idents_untouched() {
        // ENABLE inside a string literal or quoted identifier is not a state.
        let sql = "CREATE TABLE t (id NUMBER NOT NULL, note VARCHAR2(20) DEFAULT 'ENABLE')";
        parse_statement(sql, Dialect::Oracle).unwrap();
        let sql = "CREATE TABLE t (\"ENABLE\" NUMBER NOT NULL)";
        parse_statement(sql, Dialect::Oracle).unwrap();
    }

    #[test]
    fn non_constraint_enable_still_fails_as_before() {
        // No constraint anchor in the item: no blanking, original parse error.
        let err =
            parse_statement("CREATE TABLE t (id NUMBER ENABLE)", Dialect::Oracle).unwrap_err();
        assert!(matches!(err, DbError::Syntax(_)), "got {err}");
    }

    #[test]
    fn parses_oracle_explain_plan_for_as_explain() {
        let parsed =
            parse_statement("EXPLAIN PLAN FOR SELECT * FROM dual", Dialect::Oracle).unwrap();
        assert!(matches!(parsed.statement, Statement::Explain { .. }));
    }

    #[test]
    fn parses_oracle_manual_partition_ddl_as_ast() {
        let parsed = parse_statement(
            "ALTER TABLE events DROP PARTITION P_2020_01",
            Dialect::Oracle,
        )
        .unwrap();
        assert!(matches!(parsed.statement, Statement::AlterTable(_)));

        let parsed = parse_statement(
            "ALTER TABLE events TRUNCATE PARTITION P_2020_01 DROP STORAGE",
            Dialect::Oracle,
        )
        .unwrap();
        assert!(matches!(parsed.statement, Statement::Truncate(_)));
    }
}

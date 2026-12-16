//! SQL statement splitting, sqlparser integration, and Oracle clause extensions.

use std::sync::Arc;

use sqlparser::ast::Statement;
use sqlparser::dialect::{MySqlDialect, OracleDialect};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Token;
use trixdb_core::DbError;

use trixdb_core::Dialect;
use trixdb_core::sqltext::skip_leading_comments;
use trixdb_dialect_oracle::grammar as oracle;
use trixdb_dialect_oracle::partition::PartitionClause;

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
    pub bind_layout: crate::params::BindLayout,
    /// Set for the account and session statements sqlparser cannot read;
    /// `statement` is then a placeholder that nothing executes.
    pub account: Option<Box<crate::account::AccountStatement>>,
    /// Seconds specified in Oracle `FOR UPDATE ... WAIT <n>` (extracted
    /// pre-parse because `sqlparser` 0.62 only parses `NOWAIT`/`SKIP LOCKED`).
    pub for_update_wait: Option<u64>,
    /// Set for Oracle statements sqlparser cannot represent; `statement` is
    /// then a placeholder that nothing executes.
    pub extension: Option<Box<StatementExtension>>,
    /// Oracle `CREATE TABLE` clauses the sqlparser AST has no place for.
    pub create_hints: trixdb_dialect_oracle::ddl::OracleCreateHints,
    /// What the statement can do, classified once when it is built.
    effects: crate::effects::Effects,
    /// The compiled form of an `UPDATE` or `DELETE`, built on first execution.
    pub(crate) write_program: crate::mutation_program::ProgramSlot,
}

#[derive(Debug, Clone)]
pub enum StatementExtension {
    Ddl(trixdb_dialect_oracle::ddl::OracleDdlCommand),
    /// Multitable `INSERT ALL` / `INSERT FIRST`, parsed again by its executor.
    InsertAll,
}

impl ParsedStatement {
    pub fn is_ddl(&self) -> bool {
        match self.extension.as_deref() {
            Some(StatementExtension::Ddl(_)) => true,
            Some(StatementExtension::InsertAll) => false,
            None => matches!(
                self.statement,
                Statement::CreateTable(_)
                    | Statement::CreateView(_)
                    | Statement::CreateIndex(_)
                    | Statement::CreateSequence { .. }
                    | Statement::CreateDatabase { .. }
                    | Statement::CreateSchema { .. }
                    | Statement::Drop { .. }
                    | Statement::AlterTable(_)
                    | Statement::Truncate(_)
                    | Statement::Analyze(_)
            ),
        }
    }

    /// Whether the statement controls transaction boundaries (`COMMIT`, `ROLLBACK`,
    /// `START TRANSACTION`, `SET TRANSACTION`, `SAVEPOINT`, `RELEASE SAVEPOINT`).
    pub fn is_tx_control(&self) -> bool {
        matches!(
            self.statement,
            Statement::Commit { .. }
                | Statement::Rollback { .. }
                | Statement::StartTransaction { .. }
                | Statement::Savepoint { .. }
                | Statement::ReleaseSavepoint { .. }
                | Statement::Set(sqlparser::ast::Set::SetTransaction { .. })
        )
    }

    /// Whether the statement mutates session-wide state (`USE`, `SET autocommit`, `ALTER SESSION`).
    pub fn is_session_state(&self) -> bool {
        if matches!(
            self.account.as_deref(),
            Some(crate::account::AccountStatement::AlterSession(_))
        ) {
            return true;
        }
        match &self.statement {
            Statement::Use(_) => true,
            Statement::Set(sqlparser::ast::Set::SingleAssignment { variable, .. }) => variable
                .0
                .last()
                .and_then(|p| p.as_ident())
                .is_some_and(|id| id.value.eq_ignore_ascii_case("autocommit")),
            _ => false,
        }
    }

    /// Whether the statement asks for the rows it writes.
    pub fn has_returning(&self) -> bool {
        match &self.statement {
            Statement::Insert(insert) => insert.returning.is_some(),
            Statement::Update(update) => update.returning.is_some(),
            Statement::Delete(delete) => delete.returning.is_some(),
            Statement::Merge(merge) => matches!(
                merge.output,
                Some(sqlparser::ast::OutputClause::Returning { .. })
            ),
            _ => false,
        }
    }

    /// Whether the statement reports a row count.
    pub fn is_dml(&self) -> bool {
        matches!(
            self.extension.as_deref(),
            Some(StatementExtension::InsertAll)
        ) || matches!(
            self.statement,
            Statement::Insert(_)
                | Statement::Update(_)
                | Statement::Delete(_)
                | Statement::Merge(_)
        )
    }

    /// What the statement can do: reads, writes, definition changes, sequence
    /// allocation, row locks and code it may run. Computed once.
    pub fn effects(&self) -> crate::effects::Effects {
        self.effects
    }

    /// Whether a read-only session may run the statement.
    pub fn is_read_only(&self) -> bool {
        !self.effects.refused_by_read_only_session()
    }

    /// Classify the statement; every constructor ends here.
    fn finish(mut self) -> Self {
        self.effects = if let Some(account) = &self.account {
            if matches!(
                account.as_ref(),
                crate::account::AccountStatement::AlterSession(_)
            ) {
                crate::effects::Effects::NONE
            } else {
                crate::effects::Effects::schema()
            }
        } else {
            match self.extension.as_deref() {
                Some(StatementExtension::Ddl(_)) => crate::effects::Effects::schema(),
                Some(StatementExtension::InsertAll) => crate::effects::Effects {
                    reads: true,
                    writes: true,
                    invokes_code: true,
                    allocates_sequence: self.original_sql.to_ascii_uppercase().contains("NEXTVAL"),
                    ..crate::effects::Effects::NONE
                },
                None => crate::effects::classify(&self.statement),
            }
        };
        self
    }

    /// A statement a session command builds itself instead of parsing text.
    pub(crate) fn synthetic(statement: Statement, sql: &str) -> Self {
        Self {
            statement,
            ..Self::placeholder(sql, Default::default(), None)
        }
        .finish()
    }

    fn placeholder(
        sql: &str,
        bind_layout: crate::params::BindLayout,
        extension: Option<StatementExtension>,
    ) -> Self {
        Self {
            statement: Statement::Discard {
                object_type: sqlparser::ast::DiscardObject::ALL,
            },
            partition_clause: None,
            original_sql: Arc::from(sql),
            bind_layout,
            account: None,
            for_update_wait: None,
            extension: extension.map(Box::new),
            write_program: Default::default(),
            create_hints: Default::default(),
            effects: crate::effects::Effects::NONE,
        }
    }
}

/// Split input at top-level semicolons while respecting strings, quoted
/// identifiers, and line/block comments. Comments before a statement are
/// dropped, so nothing but comments is no statement at all.
/// Is this `CREATE [OR REPLACE] PROCEDURE|FUNCTION|PACKAGE|TRIGGER ...`? Such
/// a statement carries a body whose semicolons do not end it.
pub fn is_program_unit_ddl(sql: &str) -> bool {
    let rest = skip_leading_comments(sql);
    let mut words = rest.split_whitespace().map(str::to_ascii_uppercase);
    if words.next().as_deref() != Some("CREATE") {
        return false;
    }
    let mut next = words.next();
    if next.as_deref() == Some("OR") {
        words.next();
        next = words.next();
    }
    if matches!(next.as_deref(), Some("EDITIONABLE" | "NONEDITIONABLE")) {
        next = words.next();
    }
    // The routine name may follow immediately, as in `PROCEDURE p(x NUMBER)`.
    matches!(
        next.as_deref(),
        Some("PROCEDURE" | "FUNCTION" | "PACKAGE" | "TRIGGER")
    )
}

pub fn split_statements(sql: &str) -> Result<Vec<String>, DbError> {
    if is_program_unit_ddl(sql) {
        let body = sql.trim().trim_end_matches('/').trim();
        return Ok(vec![body.to_string()]);
    }
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut chars = sql.chars().peekable();
    let mut single = false;
    let mut double = false;
    let mut backtick = false;
    let mut line_comment = false;
    let mut block_comment = false;

    while let Some(ch) = chars.next() {
        if line_comment {
            current.push(ch);
            if ch == '\n' {
                line_comment = false;
            }
            continue;
        }
        if block_comment {
            current.push(ch);
            if ch == '*' && chars.peek() == Some(&'/') {
                current.push(chars.next().expect("peeked slash"));
                block_comment = false;
            }
            continue;
        }
        if single {
            current.push(ch);
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    current.push(chars.next().expect("peeked quote"));
                } else {
                    single = false;
                }
            }
            continue;
        }
        if double {
            current.push(ch);
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    current.push(chars.next().expect("peeked quote"));
                } else {
                    double = false;
                }
            }
            continue;
        }
        if backtick {
            current.push(ch);
            if ch == '`' {
                backtick = false;
            }
            continue;
        }

        match ch {
            // A `q'[...]'` literal is copied through whole: its body may hold
            // quotes and semicolons the splitter must not read, and the
            // statement keeps the text the client wrote.
            'q' | 'Q'
                if chars.peek() == Some(&'\'')
                    && !current
                        .strip_suffix(['n', 'N'])
                        .unwrap_or(&current)
                        .ends_with(is_identifier_continue) =>
            {
                current.push(ch);
                chars.next();
                current.push('\'');
                copy_quote_delimited(&mut chars, &mut current)?;
            }
            '\'' => {
                single = true;
                current.push(ch);
            }
            '"' => {
                double = true;
                current.push(ch);
            }
            '`' => {
                backtick = true;
                current.push(ch);
            }
            '-' if chars.peek() == Some(&'-') => {
                line_comment = true;
                current.push(ch);
                current.push(chars.next().expect("peeked dash"));
            }
            '/' if chars.peek() == Some(&'*') => {
                block_comment = true;
                current.push(ch);
                current.push(chars.next().expect("peeked star"));
            }
            ';' => {
                let trimmed = skip_leading_comments(&current).trim_end();
                if !trimmed.is_empty() {
                    statements.push(trimmed.to_string());
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if single || double || backtick || block_comment {
        return Err(DbError::Syntax("unterminated string or comment".into()));
    }
    let trimmed = skip_leading_comments(&current).trim_end();
    if !trimmed.is_empty() {
        statements.push(trimmed.to_string());
    }
    Ok(statements)
}

/// Copy the delimiter and body of a `q'` literal through unchanged, up to and
/// including the closing `<delimiter>'`.
fn copy_quote_delimited(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    out: &mut String,
) -> Result<(), DbError> {
    let unterminated = || DbError::Syntax("unterminated string or comment".into());
    let open = chars.next().ok_or_else(unterminated)?;
    let closer = match open {
        '[' => ']',
        '{' => '}',
        '(' => ')',
        '<' => '>',
        other => other,
    };
    out.push(open);
    loop {
        let ch = chars.next().ok_or_else(unterminated)?;
        out.push(ch);
        if ch == closer && chars.peek() == Some(&'\'') {
            out.push(chars.next().ok_or_else(unterminated)?);
            return Ok(());
        }
    }
}

fn is_identifier_continue(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$' | '#')
}

pub fn parse_statement(sql: &str, dialect: Dialect) -> Result<ParsedStatement, DbError> {
    let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Parse);
    let sql = skip_leading_comments(sql);
    // Closed frontend dispatch happens once here, at statement compilation
    // entry (G14.B). The rest of parsing and binding receives one frontend.
    let frontend = crate::dialect::Frontend::for_dialect(dialect);
    if frontend.supports_account_statements()
        && let Some(account) = crate::account::parse(sql)
    {
        return Ok(ParsedStatement {
            account: Some(Box::new(account?)),
            ..ParsedStatement::placeholder(sql, Default::default(), None)
        }
        .finish());
    }
    let original = sql;
    reject_reserved_markers(original, dialect)?;
    let sql = match dialect {
        Dialect::Oracle => without_returning_into(sql)?,
        Dialect::MySql => sql,
    };
    let text = sql;
    let mut create_hints = Default::default();
    let mut rewritten_ddl = None;
    // Every Oracle clause pass lexes the whole statement, to find DDL,
    // multitable inserts or clauses a plain query or DML statement cannot
    // contain.
    let plain = dialect == Dialect::Oracle && oracle::is_plain_statement(sql);
    if dialect == Dialect::Oracle && !plain {
        if let Some(command) = trixdb_dialect_oracle::ddl::parse_oracle_ddl_statement(sql)? {
            return Ok(ParsedStatement::placeholder(
                sql,
                Default::default(),
                Some(StatementExtension::Ddl(command)),
            )
            .finish());
        }
        if let Some(layout) = crate::dml::scan_insert_all(sql, dialect)? {
            return Ok(ParsedStatement::placeholder(
                sql,
                layout,
                Some(StatementExtension::InsertAll),
            )
            .finish());
        }
        if let Some(preprocessed) = trixdb_dialect_oracle::ddl::preprocess_oracle_ddl(sql)? {
            create_hints = preprocessed.hints;
            rewritten_ddl = Some(preprocessed.sql);
        }
    }
    let sql = rewritten_ddl.as_deref().unwrap_or(text);
    // Tokenize once per text variant, rewriting every placeholder occurrence
    // into an internal occurrence token and fixing its slot lexically before
    // the planner ever visits an expression.
    let parse_with = |text: &str| -> Result<(Vec<Statement>, crate::params::BindLayout), DbError> {
        let scanned = crate::params::scan_statement(text, dialect)?;
        let parsed = match &frontend {
            crate::dialect::Frontend::Oracle(_) => Parser::new(&OracleDialect {})
                .with_tokens_with_locations(scanned.tokens)
                .parse_statements(),
            crate::dialect::Frontend::MySql(_) => Parser::new(&MySqlDialect {})
                .with_tokens_with_locations(scanned.tokens)
                .parse_statements(),
        };
        parsed
            .map(|statements| (statements, scanned.layout))
            .map_err(|error| {
                // Positions name the text the client sent, not the rewritten one.
                DbError::Syntax(crate::origin::relocate_message(
                    error.to_string(),
                    text,
                    original,
                ))
            })
    };
    let (mut statements, bind_layout, partition_clause, for_update_wait) = match &frontend {
        crate::dialect::Frontend::Oracle(_) => {
            let parsed = oracle::parse_statements(sql, plain, parse_with, |text| {
                Ok(crate::params::scan_statement(text, dialect)?.layout)
            })?;
            (
                parsed.statements,
                parsed.layout,
                parsed.partition_clause,
                parsed.for_update_wait,
            )
        }
        crate::dialect::Frontend::MySql(_) => {
            let (statements, layout) =
                trixdb_dialect_mysql::grammar::parse_statements(sql, parse_with)?;
            (statements, layout, None, None)
        }
    };
    if statements.len() != 1 {
        return Err(DbError::Syntax(format!(
            "expected one statement, parsed {}",
            statements.len()
        )));
    }
    let mut statement = statements.remove(0);
    match &frontend {
        crate::dialect::Frontend::Oracle(_) => trixdb_dialect_oracle::headings::pin_headings(
            &mut statement,
            original,
            crate::planner::oracle_heading_of,
        ),
        crate::dialect::Frontend::MySql(_) => {
            trixdb_dialect_mysql::headings::pin_headings(&mut statement, original)
        }
    }
    Ok(ParsedStatement {
        statement,
        partition_clause,
        original_sql: Arc::from(original),
        bind_layout,
        account: None,
        for_update_wait,
        extension: None,
        create_hints,
        effects: crate::effects::Effects::NONE,
        write_program: Default::default(),
    }
    .finish())
}

/// Refuse client text that spells a name the grammar passes add for themselves:
/// accepted, it would be read as the engine's own marker.
fn reject_reserved_markers(sql: &str, dialect: Dialect) -> Result<(), DbError> {
    if !sql
        .as_bytes()
        .windows(4)
        .any(|window| window.eq_ignore_ascii_case(b"TRIX"))
        && !sql.contains("__NEW_ROW")
    {
        return Ok(());
    }
    for token in crate::params::scan_statement(sql, dialect)?.tokens {
        let reserved = match &token.token {
            Token::Word(word) => {
                let name = word.value.to_ascii_uppercase();
                ["TRIXDB$", "TRIX$", "__TRIXDB_"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                    || name == "__NEW_ROW"
            }
            Token::SingleQuotedString(text) => text.starts_with(trixdb_ir::json_spec::MARK),
            _ => false,
        };
        if reserved {
            return Err(DbError::Syntax(format!(
                "`{}` is a reserved name",
                token.token
            )));
        }
    }
    Ok(())
}

/// A client's `RETURNING <items> INTO <binds>` without its `INTO` list. The
/// OUT binds take no input value: the statement's rows carry one column per
/// OUT bind, in order. Other text, stored program bodies included, is returned
/// unchanged.
fn without_returning_into(sql: &str) -> Result<&str, DbError> {
    let verb: String = sql
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_uppercase();
    if !matches!(verb.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE")
        || !sql.to_ascii_uppercase().contains("RETURNING")
    {
        return Ok(sql);
    }
    let scanned = crate::params::scan_statement(sql, Dialect::Oracle)?;
    let mut depth = 0usize;
    let mut returning = false;
    let mut items = 1usize;
    let mut into = false;
    let mut targets = 0usize;
    for token in &scanned.tokens {
        match &token.token {
            Token::Whitespace(_) | Token::SemiColon | Token::EOF => {}
            Token::Word(word)
                if depth == 0
                    && word.quote_style.is_none()
                    && word.value.eq_ignore_ascii_case("RETURNING") =>
            {
                returning = true;
                items = 1;
                into = false;
            }
            Token::Word(word)
                if depth == 0
                    && returning
                    && !into
                    && word.quote_style.is_none()
                    && word.value.eq_ignore_ascii_case("INTO") =>
            {
                into = true;
            }
            Token::Placeholder(_) if into => targets += 1,
            Token::Comma if into => {}
            _ if into => return Ok(sql),
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            Token::Comma if returning && depth == 0 => items += 1,
            _ => {}
        }
    }
    if !into || targets == 0 {
        return Ok(sql);
    }
    if targets != items {
        return Err(DbError::Syntax(format!(
            "RETURNING names {items} expressions but INTO names {targets} binds"
        )));
    }
    let occurrences = &scanned.layout.occurrences;
    let Some(first) = occurrences.get(occurrences.len().saturating_sub(targets)) else {
        return Ok(sql);
    };
    // Only whitespace separates `INTO` from the first OUT bind.
    let head = sql[..first.byte_start].trim_end();
    let cut = head.len().saturating_sub("INTO".len());
    match head.get(cut..) {
        Some(word) if word.eq_ignore_ascii_case("INTO") => Ok(head[..cut].trim_end()),
        _ => Ok(sql),
    }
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
        parse_statement("SELECT 'TRIXDB$x' AS trixdb_note FROM dual", Dialect::Oracle).unwrap();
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
        lexical("SELECT 'it''s :x', 'say \"?\"', :x FROM dual", o, &[(":x", 0)]);
        // q-quotes with every delimiter shape, holding quotes and binds.
        lexical("SELECT q'[a ' :b ;]', q'{''}', q'!x'!', :c FROM dual", o, &[(":c", 0)]);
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
        lexical("SELECT :2, :1, :2 FROM dual", o, &[(":2", 1), (":1", 0), (":2", 1)]);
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
    fn splits_semicolons_outside_strings() {
        let parts = split_statements("select ';'; select 2;").unwrap();
        assert_eq!(parts.len(), 2);
    }

    #[test]
    fn splitting_drops_comments_around_statements_only() {
        let script = "-- one; not two\nselect 1 /* kept */ from dual; /* a */ -- b\n\
                      select '-- text' from dual;\n-- the end";
        assert_eq!(
            split_statements(script).unwrap(),
            [
                "select 1 /* kept */ from dual",
                "select '-- text' from dual"
            ]
        );
        assert!(split_statements("-- nothing\n/* here */").unwrap().is_empty());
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
    fn oracle_enforcement_changing_states_fail_honestly() {
        for (sql, state) in [
            ("CREATE TABLE t (id NUMBER PRIMARY KEY DISABLE VALIDATE)", "DISABLE"),
            ("CREATE TABLE t (id NUMBER, CONSTRAINT ck CHECK (id > 0) NOVALIDATE)", "NOVALIDATE"),
        ] {
            let err = parse_statement(sql, Dialect::Oracle).unwrap_err();
            let text = err.to_string();
            assert!(
                text.contains(state),
                "{sql}: expected `{state}` in error, got {text}"
            );
        }
    }

    #[test]
    fn unnamed_not_null_disable_parses_as_no_constraint() {
        parse_statement("CREATE TABLE t (id NUMBER NOT NULL DISABLE)", Dialect::Oracle).unwrap();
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
        let err = parse_statement("CREATE TABLE t (id NUMBER ENABLE)", Dialect::Oracle).unwrap_err();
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

//! Oracle DDL grammar that sqlparser cannot read: the extension statements'
//! syntax tree and parsers, and the `CREATE TABLE` clauses stripped before
//! parsing. Execution stays with the engine.

use sqlparser::ast::{
    ColumnDef as AstColumnDef, ColumnOptionDef, Ident, ObjectName, TableConstraint,
};
use sqlparser::dialect::OracleDialect;
use sqlparser::keywords::Keyword;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, TokenWithSpan, Tokenizer};
use trixdb_core::{ConstraintState, DbError, SequenceFault};

pub use trixdb_frontend_support::ddl::{
    OracleConstraintKind, OracleConstraintStateHint, OracleCreateHints,
};

/// Output of [`preprocess_oracle_ddl`]: rewritten SQL parseable by sqlparser
/// plus any semantic hints stripped during preprocessing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreprocessedOracleDdl {
    pub sql: String,
    pub hints: OracleCreateHints,
}

/// `ALTER SEQUENCE` clause options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlterSequenceOption {
    IncrementBy(i64),
    /// `Some(n)` for `MINVALUE n`; `None` for `NOMINVALUE`.
    MinValue(Option<i64>),
    /// `Some(n)` for `MAXVALUE n`; `None` for `NOMAXVALUE`.
    MaxValue(Option<i64>),
    Cycle(bool),
    /// `Some(n)` for `CACHE n`; `None` for `NOCACHE`.
    Cache(Option<i64>),
    Order(bool),
}

/// Oracle `MODIFY` column specification (type may be omitted).
#[derive(Debug, Clone, PartialEq)]
pub struct OracleModifyColumn {
    pub name: Ident,
    pub data_type: Option<sqlparser::ast::DataType>,
    pub options: Vec<ColumnOptionDef>,
    pub default_on_null: bool,
}

/// Oracle-specific `ALTER TABLE` operations beyond `sqlparser` 0.62's AST.
#[derive(Debug, Clone, PartialEq)]
pub enum OracleAlterTableOp {
    AddColumn {
        column: AstColumnDef,
        default_on_null: bool,
    },
    AddConstraint(TableConstraint),
    /// `ENABLE [VALIDATE|NOVALIDATE] CONSTRAINT name` /
    /// `DISABLE [VALIDATE|NOVALIDATE] CONSTRAINT name`.
    SetConstraintState {
        name: Ident,
        state: ConstraintState,
    },
    ModifyColumns(Vec<OracleModifyColumn>),
    DropColumns {
        columns: Vec<Ident>,
        cascade: bool,
    },
    SetUnusedColumns {
        columns: Vec<Ident>,
        cascade: bool,
    },
}

/// Parsed Oracle-specific `ALTER TABLE` statement.
#[derive(Debug, Clone, PartialEq)]
pub struct OracleAlterTable {
    pub table_name: ObjectName,
    pub operations: Vec<OracleAlterTableOp>,
}

/// Oracle DDL utility statements and `ALTER TABLE`/`ALTER SEQUENCE` extensions
/// not natively parsed or dispatched by `sqlparser` 0.62.
#[derive(Debug, Clone, PartialEq)]
pub enum OracleDdlCommand {
    CommentOnTable {
        target: ObjectName,
        comment: Option<String>,
    },
    CommentOnColumn {
        target: ObjectName,
        comment: Option<String>,
    },
    CreateSynonym {
        or_replace: bool,
        public: bool,
        name: ObjectName,
        target: ObjectName,
    },
    DropSynonym {
        public: bool,
        if_exists: bool,
        name: ObjectName,
        force: bool,
    },
    AlterSequence {
        name: ObjectName,
        options: Vec<AlterSequenceOption>,
    },
    AlterTable(OracleAlterTable),
    /// `LOCK TABLE t [, ...] IN <mode> MODE [NOWAIT | WAIT n]`.
    LockTable {
        tables: Vec<ObjectName>,
        exclusive: bool,
        wait_seconds: Option<u64>,
        nowait: bool,
    },
    /// `CREATE [OR REPLACE] PROCEDURE | FUNCTION | PACKAGE [BODY] | TRIGGER`.
    /// The full statement text is the stored definition; it is parsed when the
    /// unit runs.
    CreateProgramUnit {
        or_replace: bool,
        kind: trixdb_catalog::catalog::ProgramUnitKind,
        name: ObjectName,
        source: String,
    },
    DropProgramUnit {
        kind: trixdb_catalog::catalog::ProgramUnitKind,
        name: ObjectName,
    },
    /// `ALTER TRIGGER name ENABLE | DISABLE`.
    AlterTrigger {
        name: ObjectName,
        disabled: bool,
    },
}

fn tokenize_non_ws(sql: &str) -> Result<Vec<TokenWithSpan>, DbError> {
    let tokens = Tokenizer::new(&OracleDialect {}, sql)
        .tokenize_with_location()
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    Ok(tokens
        .into_iter()
        .filter(|t| !matches!(t.token, Token::Whitespace(_)))
        .collect())
}

fn tok_is_kw(tok: Option<&TokenWithSpan>, kw: Keyword) -> bool {
    matches!(tok.map(|t| &t.token), Some(Token::Word(w)) if w.quote_style.is_none() && w.keyword == kw)
}

fn tok_is_word(tok: Option<&TokenWithSpan>, upper: &str) -> bool {
    matches!(
        tok.map(|t| &t.token),
        Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(upper)
    )
}

/// Parse Oracle DDL statements that `sqlparser` 0.62 cannot read (or parses
/// differently):
/// - `COMMENT ON TABLE / COLUMN`
/// - `CREATE [OR REPLACE] [PUBLIC] SYNONYM`
/// - `DROP [PUBLIC] SYNONYM`
/// - `ALTER SEQUENCE`
/// - `ALTER TABLE ... ADD (...)`, `MODIFY ...`, `DROP (...)`, `SET UNUSED ...`
///
/// Returns `Ok(None)` for any other SQL statement so standard parsing proceeds.
pub fn parse_oracle_ddl_statement(sql: &str) -> Result<Option<OracleDdlCommand>, DbError> {
    let tokens = tokenize_non_ws(sql)?;
    if tokens.is_empty() {
        return Ok(None);
    }
    if tok_is_kw(tokens.first(), Keyword::COMMENT) && tok_is_kw(tokens.get(1), Keyword::ON) {
        return parse_comment_on(&tokens).map(Some);
    }
    if tok_is_kw(tokens.first(), Keyword::CREATE) {
        let mut idx = 1usize;
        if tok_is_kw(tokens.get(idx), Keyword::OR)
            && tok_is_kw(tokens.get(idx + 1), Keyword::REPLACE)
        {
            idx += 2;
        }
        if tok_is_kw(tokens.get(idx), Keyword::PUBLIC) {
            idx += 1;
        }
        if tok_is_word(tokens.get(idx), "SYNONYM") {
            return parse_create_synonym(&tokens).map(Some);
        }
        let or_replace = idx == 3;
        if tok_is_word(tokens.get(idx), "EDITIONABLE")
            || tok_is_word(tokens.get(idx), "NONEDITIONABLE")
        {
            idx += 1;
        }
        if let Some((kind, after)) = program_unit_kind(&tokens, idx) {
            let mut parser = new_oracle_parser(tokens[after..].to_vec());
            let name = parser
                .parse_object_name(false)
                .map_err(|e| DbError::Syntax(e.to_string()))?;
            let source = sql.trim().trim_end_matches('/').trim().to_string();
            return Ok(Some(OracleDdlCommand::CreateProgramUnit {
                or_replace,
                kind,
                name,
                source,
            }));
        }
        return Ok(None);
    }
    if tok_is_kw(tokens.first(), Keyword::DROP) {
        let mut idx = 1usize;
        if tok_is_kw(tokens.get(idx), Keyword::PUBLIC) {
            idx += 1;
        }
        if tok_is_word(tokens.get(idx), "SYNONYM") {
            return parse_drop_synonym(&tokens).map(Some);
        }
        if let Some((kind, after)) = program_unit_kind(&tokens, idx) {
            let mut parser = new_oracle_parser(tokens[after..].to_vec());
            let name = parser
                .parse_object_name(false)
                .map_err(|e| DbError::Syntax(e.to_string()))?;
            if kind == trixdb_catalog::catalog::ProgramUnitKind::Type {
                let next = parser.next_token();
                if tok_is_word(Some(&next), "FORCE") {
                    ensure_eof(&mut parser)?;
                } else if !matches!(next.token, Token::EOF | Token::SemiColon) {
                    return Err(DbError::Syntax(format!(
                        "unexpected token `{}`",
                        next.token
                    )));
                }
            } else {
                ensure_eof(&mut parser)?;
            }
            return Ok(Some(OracleDdlCommand::DropProgramUnit { kind, name }));
        }
        return Ok(None);
    }
    if tok_is_kw(tokens.first(), Keyword::LOCK) && tok_is_kw(tokens.get(1), Keyword::TABLE) {
        return parse_lock_table(&tokens).map(Some);
    }
    if tok_is_kw(tokens.first(), Keyword::ALTER) {
        if tok_is_kw(tokens.get(1), Keyword::SEQUENCE) {
            return parse_alter_sequence(&tokens).map(Some);
        }
        if tok_is_kw(tokens.get(1), Keyword::TABLE) {
            trixdb_frontend_support::shape::refuse_long_chains(&tokens)?;
            return parse_oracle_alter_table(&tokens);
        }
        if tok_is_word(tokens.get(1), "TRIGGER") {
            let mut parser = new_oracle_parser(tokens.to_vec());
            parser
                .expect_keyword(Keyword::ALTER)
                .map_err(|e| DbError::Syntax(e.to_string()))?;
            let trigger = parser
                .next_token()
                .token;
            if !matches!(&trigger, Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case("TRIGGER"))
            {
                return Err(DbError::Syntax("expected TRIGGER after ALTER".into()));
            }
            let name = parser
                .parse_object_name(false)
                .map_err(|e| DbError::Syntax(e.to_string()))?;
            let state = parser.next_token().token;
            let disabled = match &state {
                Token::Word(w)
                    if w.quote_style.is_none() && w.value.eq_ignore_ascii_case("DISABLE") =>
                {
                    true
                }
                Token::Word(w)
                    if w.quote_style.is_none() && w.value.eq_ignore_ascii_case("ENABLE") =>
                {
                    false
                }
                _ => {
                    return Err(DbError::Syntax(format!(
                        "expected ENABLE or DISABLE after trigger name, found `{state}`"
                    )));
                }
            };
            ensure_eof(&mut parser)?;
            return Ok(Some(OracleDdlCommand::AlterTrigger { name, disabled }));
        }
    }
    Ok(None)
}

fn new_oracle_parser(tokens: Vec<TokenWithSpan>) -> Parser<'static> {
    // Leak is avoided because Dialect is a zero-sized &'static OracleDialect.
    static DIALECT: OracleDialect = OracleDialect {};
    Parser::new(&DIALECT).with_tokens_with_locations(tokens)
}

fn ensure_eof(parser: &mut Parser<'_>) -> Result<(), DbError> {
    let next = parser.next_token();
    if matches!(next.token, Token::EOF | Token::SemiColon) {
        Ok(())
    } else {
        Err(DbError::Syntax(format!(
            "unexpected token `{}`",
            next.token
        )))
    }
}

/// The program-unit kind named at `tokens[idx..]` and the index after it.
fn program_unit_kind(
    tokens: &[TokenWithSpan],
    idx: usize,
) -> Option<(trixdb_catalog::catalog::ProgramUnitKind, usize)> {
    use trixdb_catalog::catalog::ProgramUnitKind as Kind;
    let word = |at: usize, upper: &str| tok_is_word(tokens.get(at), upper);
    if word(idx, "PROCEDURE") {
        Some((Kind::Procedure, idx + 1))
    } else if word(idx, "FUNCTION") {
        Some((Kind::Function, idx + 1))
    } else if word(idx, "TRIGGER") {
        Some((Kind::Trigger, idx + 1))
    } else if word(idx, "PACKAGE") && word(idx + 1, "BODY") {
        Some((Kind::PackageBody, idx + 2))
    } else if word(idx, "PACKAGE") {
        Some((Kind::PackageSpec, idx + 1))
    } else if word(idx, "TYPE") && !word(idx + 1, "BODY") {
        Some((Kind::Type, idx + 1))
    } else {
        None
    }
}

/// What a `CREATE TYPE` declaration defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OracleTypeKind {
    Object,
    Collection,
}

/// The catalog-visible shape of a user-defined type declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OracleTypeHeader {
    pub kind: OracleTypeKind,
    /// Declaring attributes (members that are not method specifications).
    pub attributes: usize,
}

/// Read the kind of user-defined type in a stored `CREATE TYPE` statement.
/// Only the basic object type and collection forms are implemented.
pub fn parse_oracle_type_header(sql: &str) -> Result<OracleTypeHeader, DbError> {
    let tokens = tokenize_non_ws(sql)?;
    let bad = || DbError::Syntax("expected CREATE [OR REPLACE] TYPE name AS ...".into());
    let mut idx = 0usize;
    if !tok_is_word(tokens.get(idx), "CREATE") {
        return Err(bad());
    }
    idx += 1;
    if tok_is_word(tokens.get(idx), "OR") && tok_is_word(tokens.get(idx + 1), "REPLACE") {
        idx += 2;
    }
    if tok_is_word(tokens.get(idx), "EDITIONABLE")
        || tok_is_word(tokens.get(idx), "NONEDITIONABLE")
    {
        idx += 1;
    }
    if !tok_is_word(tokens.get(idx), "TYPE") {
        return Err(bad());
    }
    idx += 1;
    if !matches!(tokens.get(idx).map(|t| &t.token), Some(Token::Word(_))) {
        return Err(bad());
    }
    idx += 1;
    while matches!(
        tokens.get(idx).map(|t| &t.token),
        Some(Token::Period)
    ) {
        idx += 1;
        if !matches!(tokens.get(idx).map(|t| &t.token), Some(Token::Word(_))) {
            return Err(bad());
        }
        idx += 1;
    }
    while idx < tokens.len() {
        if tok_is_word(tokens.get(idx), "AS") || tok_is_word(tokens.get(idx), "IS") {
            idx += 1;
            break;
        }
        idx += 1;
    }
    let word_at = |at: usize| {
        match tokens.get(at).map(|t| &t.token) {
            Some(Token::Word(w)) if w.quote_style.is_none() => {
                Some(w.value.to_ascii_uppercase())
            }
            _ => None,
        }
    };
    let form = word_at(idx).ok_or_else(bad)?;
    match form.as_str() {
        "OBJECT" => {
            idx += 1;
            let mut attributes = 0usize;
            if matches!(
                tokens.get(idx).map(|t| &t.token),
                Some(Token::LParen)
            ) {
                let mut depth = 0usize;
                let mut at_item_start = true;
                let mut method_item = false;
                let mut item_word: Option<String> = None;
                for token in &tokens[idx..] {
                    match &token.token {
                        Token::LParen => {
                            depth += 1;
                            if depth == 1 {
                                at_item_start = true;
                                method_item = false;
                                item_word = None;
                            }
                        }
                        Token::RParen => {
                            if depth == 0 {
                                break;
                            }
                            depth -= 1;
                            if depth == 0 {
                                if !at_item_start && !method_item {
                                    attributes += 1;
                                }
                                break;
                            }
                        }
                        Token::Comma if depth == 1 => {
                            if !at_item_start && !method_item {
                                attributes += 1;
                            }
                            at_item_start = true;
                            method_item = false;
                            item_word = None;
                        }
                        Token::Word(word) if depth == 1 && at_item_start => {
                            let upper = word.value.to_ascii_uppercase();
                            if matches!(
                                upper.as_str(),
                                "MEMBER" | "STATIC" | "CONSTRUCTOR" | "ORDER" | "MAP"
                            ) {
                                method_item = true;
                            }
                            item_word = Some(upper);
                            at_item_start = false;
                        }
                        Token::Whitespace(_) => {}
                        _ if depth == 1 && at_item_start => {
                            at_item_start = false;
                        }
                        _ => {
                            let _ = &item_word;
                        }
                    }
                }
            }
            Ok(OracleTypeHeader {
                kind: OracleTypeKind::Object,
                attributes,
            })
        }
        "TABLE" | "VARRAY" | "VARYING" => Ok(OracleTypeHeader {
            kind: OracleTypeKind::Collection,
            attributes: 0,
        }),
        other => Err(DbError::Unsupported(format!(
            "CREATE TYPE AS {other} is not supported"
        ))),
    }
}

fn parse_comment_on(tokens: &[TokenWithSpan]) -> Result<OracleDdlCommand, DbError> {
    let mut parser = new_oracle_parser(tokens.to_vec());
    parser
        .expect_keyword(Keyword::COMMENT)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    parser
        .expect_keyword(Keyword::ON)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let is_table = parser.parse_keyword(Keyword::TABLE);
    let is_column = !is_table && parser.parse_keyword(Keyword::COLUMN);
    if !is_table && !is_column {
        return Err(DbError::Unsupported(
            "COMMENT ON only supports TABLE and COLUMN".into(),
        ));
    }
    let target = parser
        .parse_object_name(false)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    parser
        .expect_keyword(Keyword::IS)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let next = parser.next_token();
    let comment = match next.token {
        Token::SingleQuotedString(s) => Some(s),
        _ => {
            return Err(DbError::Syntax(format!(
                "expected string literal after IS in COMMENT ON, found `{}`",
                next.token
            )));
        }
    };
    ensure_eof(&mut parser)?;
    Ok(if is_table {
        OracleDdlCommand::CommentOnTable { target, comment }
    } else {
        OracleDdlCommand::CommentOnColumn { target, comment }
    })
}

fn parse_create_synonym(tokens: &[TokenWithSpan]) -> Result<OracleDdlCommand, DbError> {
    let mut parser = new_oracle_parser(tokens.to_vec());
    parser
        .expect_keyword(Keyword::CREATE)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let or_replace = if parser.parse_keyword(Keyword::OR) {
        parser
            .expect_keyword(Keyword::REPLACE)
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        true
    } else {
        false
    };
    let public = parser.parse_keyword(Keyword::PUBLIC);
    let syn_tok = parser.next_token();
    if !tok_is_word(Some(&syn_tok), "SYNONYM") {
        return Err(DbError::Syntax("expected SYNONYM".into()));
    }
    let name = parser
        .parse_object_name(false)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    parser
        .expect_keyword(Keyword::FOR)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let target = parser
        .parse_object_name(false)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    ensure_eof(&mut parser)?;
    Ok(OracleDdlCommand::CreateSynonym {
        or_replace,
        public,
        name,
        target,
    })
}

fn parse_drop_synonym(tokens: &[TokenWithSpan]) -> Result<OracleDdlCommand, DbError> {
    let mut parser = new_oracle_parser(tokens.to_vec());
    parser
        .expect_keyword(Keyword::DROP)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let public = parser.parse_keyword(Keyword::PUBLIC);
    let syn_tok = parser.next_token();
    if !tok_is_word(Some(&syn_tok), "SYNONYM") {
        return Err(DbError::Syntax("expected SYNONYM".into()));
    }
    let if_exists = if parser.parse_keyword(Keyword::IF) {
        parser
            .expect_keyword(Keyword::EXISTS)
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        true
    } else {
        false
    };
    let name = parser
        .parse_object_name(false)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let force = parser.parse_keyword(Keyword::FORCE);
    ensure_eof(&mut parser)?;
    Ok(OracleDdlCommand::DropSynonym {
        public,
        if_exists,
        name,
        force,
    })
}

fn parse_signed_i64(parser: &mut Parser<'_>) -> Result<i64, DbError> {
    let neg = parser.consume_token(&Token::Minus);
    if !neg {
        let _ = parser.consume_token(&Token::Plus);
    }
    let tok = parser.next_token();
    let Token::Number(num_str, _) = tok.token else {
        return Err(DbError::Syntax(format!(
            "expected integer in ALTER SEQUENCE, found `{}`",
            tok.token
        )));
    };
    let abs_val: i128 = num_str
        .parse()
        .map_err(|_| DbError::Syntax(format!("invalid integer `{num_str}`")))?;
    let signed = if neg { -abs_val } else { abs_val };
    i64::try_from(signed).map_err(|_| DbError::Sequence {
        name: String::new(),
        fault: SequenceFault::ValueOutOfRange,
    })
}

fn parse_alter_sequence(tokens: &[TokenWithSpan]) -> Result<OracleDdlCommand, DbError> {
    let mut parser = new_oracle_parser(tokens.to_vec());
    parser
        .expect_keyword(Keyword::ALTER)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    parser
        .expect_keyword(Keyword::SEQUENCE)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let name = parser
        .parse_object_name(false)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let mut options = Vec::new();
    loop {
        let peek = parser.peek_token();
        if matches!(peek.token, Token::EOF | Token::SemiColon) {
            break;
        }
        if parser.parse_keyword(Keyword::START) {
            return Err(DbError::Sequence {
                name: name.to_string(),
                fault: SequenceFault::StartNotAlterable,
            });
        } else if parser.parse_keyword(Keyword::INCREMENT) {
            let _ = parser.parse_keyword(Keyword::BY);
            options.push(AlterSequenceOption::IncrementBy(parse_signed_i64(
                &mut parser,
            )?));
        } else if parser.parse_keyword(Keyword::MINVALUE) {
            options.push(AlterSequenceOption::MinValue(Some(parse_signed_i64(
                &mut parser,
            )?)));
        } else if parser.parse_keyword(Keyword::MAXVALUE) {
            options.push(AlterSequenceOption::MaxValue(Some(parse_signed_i64(
                &mut parser,
            )?)));
        } else if parser.parse_keyword(Keyword::CACHE) {
            options.push(AlterSequenceOption::Cache(Some(parse_signed_i64(
                &mut parser,
            )?)));
        } else if parser.parse_keyword(Keyword::CYCLE) {
            options.push(AlterSequenceOption::Cycle(true));
        } else if parser.parse_keyword(Keyword::ORDER) {
            options.push(AlterSequenceOption::Order(true));
        } else if parser.parse_keyword(Keyword::NO) {
            if parser.parse_keyword(Keyword::MINVALUE) {
                options.push(AlterSequenceOption::MinValue(None));
            } else if parser.parse_keyword(Keyword::MAXVALUE) {
                options.push(AlterSequenceOption::MaxValue(None));
            } else if parser.parse_keyword(Keyword::CACHE) {
                options.push(AlterSequenceOption::Cache(None));
            } else if parser.parse_keyword(Keyword::CYCLE) {
                options.push(AlterSequenceOption::Cycle(false));
            } else if parser.parse_keyword(Keyword::ORDER) {
                options.push(AlterSequenceOption::Order(false));
            } else {
                return Err(DbError::Syntax(
                    "unexpected keyword after NO in ALTER SEQUENCE".into(),
                ));
            }
        } else {
            let tok = parser.next_token();
            if tok_is_word(Some(&tok), "NOMINVALUE") {
                options.push(AlterSequenceOption::MinValue(None));
            } else if tok_is_word(Some(&tok), "NOMAXVALUE") {
                options.push(AlterSequenceOption::MaxValue(None));
            } else if tok_is_word(Some(&tok), "NOCACHE") {
                options.push(AlterSequenceOption::Cache(None));
            } else if tok_is_word(Some(&tok), "NOCYCLE") {
                options.push(AlterSequenceOption::Cycle(false));
            } else if tok_is_word(Some(&tok), "NOORDER") {
                options.push(AlterSequenceOption::Order(false));
            } else {
                return Err(DbError::Syntax(format!(
                    "unexpected option `{}` in ALTER SEQUENCE",
                    tok.token
                )));
            }
        }
    }
    if options.is_empty() {
        return Err(DbError::Syntax(
            "ALTER SEQUENCE requires at least one option".into(),
        ));
    }
    Ok(OracleDdlCommand::AlterSequence { name, options })
}

/// Filter out Oracle `ON NULL` after `DEFAULT` and constraint-state `ENABLE`/`VALIDATE`
/// inside a column-definition token slice, returning whether `DEFAULT ON NULL` was
/// present. Rejects enforcement-changing states (`DISABLE`/`NOVALIDATE`/etc.).
fn strip_oracle_col_modifiers(
    tokens: Vec<TokenWithSpan>,
) -> Result<(Vec<TokenWithSpan>, bool), DbError> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut default_on_null = false;
    let mut has_constraint_anchor = false;
    let mut i = 0usize;
    while i < tokens.len() {
        if tok_is_kw(Some(&tokens[i]), Keyword::DEFAULT)
            && tok_is_kw(tokens.get(i + 1), Keyword::ON)
            && tok_is_kw(tokens.get(i + 2), Keyword::NULL)
        {
            out.push(tokens[i].clone());
            default_on_null = true;
            i += 3;
            continue;
        }
        if tok_is_kw(Some(&tokens[i]), Keyword::CONSTRAINT)
            || tok_is_kw(Some(&tokens[i]), Keyword::UNIQUE)
            || tok_is_kw(Some(&tokens[i]), Keyword::CHECK)
            || tok_is_kw(Some(&tokens[i]), Keyword::REFERENCES)
            || tok_is_kw(Some(&tokens[i]), Keyword::FOREIGN)
            || tok_is_kw(Some(&tokens[i]), Keyword::NULL)
            || (tok_is_kw(Some(&tokens[i]), Keyword::PRIMARY)
                && tok_is_kw(tokens.get(i + 1), Keyword::KEY))
        {
            has_constraint_anchor = true;
        }
        if has_constraint_anchor {
            if tok_is_kw(Some(&tokens[i]), Keyword::ENABLE)
                || tok_is_kw(Some(&tokens[i]), Keyword::VALIDATE)
            {
                i += 1;
                continue;
            }
            if tok_is_word(Some(&tokens[i]), "DISABLE")
                || tok_is_word(Some(&tokens[i]), "NOVALIDATE")
                || tok_is_word(Some(&tokens[i]), "DEFERRABLE")
                || tok_is_word(Some(&tokens[i]), "RELY")
                || tok_is_word(Some(&tokens[i]), "NORELY")
            {
                return Err(DbError::Unsupported(format!(
                    "Oracle constraint state `{}` changes enforcement or validation and is not implemented",
                    tokens[i].token
                )));
            }
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    Ok((out, default_on_null))
}

fn split_top_level_comma_tokens(tokens: &[TokenWithSpan]) -> Vec<Vec<TokenWithSpan>> {
    let mut groups = Vec::new();
    let mut cur = Vec::new();
    let mut depth = 0usize;
    for tok in tokens {
        match tok.token {
            Token::LParen => {
                depth += 1;
                cur.push(tok.clone());
            }
            Token::RParen => {
                depth = depth.saturating_sub(1);
                cur.push(tok.clone());
            }
            Token::Comma if depth == 0 => {
                groups.push(std::mem::take(&mut cur));
            }
            _ => cur.push(tok.clone()),
        }
    }
    if !cur.is_empty() {
        groups.push(cur);
    }
    groups
}

fn extract_parenthesized_slice(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Result<(Vec<TokenWithSpan>, usize), DbError> {
    if !matches!(tokens.get(start).map(|t| &t.token), Some(Token::LParen)) {
        return Err(DbError::Syntax("expected `(`".into()));
    }
    let mut depth = 1usize;
    let mut i = start + 1;
    while i < tokens.len() && depth > 0 {
        match tokens[i].token {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Ok((tokens[start + 1..i].to_vec(), i + 1));
        }
        i += 1;
    }
    Err(DbError::Syntax("unclosed `(` in ALTER TABLE".into()))
}

fn parse_lock_table(tokens: &[TokenWithSpan]) -> Result<OracleDdlCommand, DbError> {
    let mut parser = new_oracle_parser(tokens.to_vec());
    parser
        .expect_keyword(Keyword::LOCK)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    parser
        .expect_keyword(Keyword::TABLE)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let mut tables = vec![
        parser
            .parse_object_name(false)
            .map_err(|e| DbError::Syntax(e.to_string()))?,
    ];
    while parser.consume_token(&Token::Comma) {
        tables.push(
            parser
                .parse_object_name(false)
                .map_err(|e| DbError::Syntax(e.to_string()))?,
        );
    }
    parser
        .expect_keyword(Keyword::IN)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let exclusive = if parser.parse_keyword(Keyword::EXCLUSIVE) {
        true
    } else if parser.parse_keyword(Keyword::SHARE) {
        if parser.parse_keyword(Keyword::ROW) {
            parser
                .expect_keyword(Keyword::EXCLUSIVE)
                .map_err(|e| DbError::Syntax(e.to_string()))?;
            true
        } else {
            let _ = parser.parse_keyword(Keyword::UPDATE);
            false
        }
    } else if parser.parse_keyword(Keyword::ROW) {
        if parser.parse_keyword(Keyword::SHARE) {
            false
        } else {
            parser
                .expect_keyword(Keyword::EXCLUSIVE)
                .map_err(|e| DbError::Syntax(e.to_string()))?;
            true
        }
    } else {
        return Err(DbError::Syntax("expected lock mode in LOCK TABLE".into()));
    };
    parser
        .expect_keyword(Keyword::MODE)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let mut nowait = false;
    let mut wait_seconds = None;
    if parser.parse_keyword(Keyword::NOWAIT) {
        nowait = true;
    } else if matches!(
        &parser.peek_token().token,
        Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case("WAIT")
    ) {
        let _ = parser.next_token();
        let tok = parser.next_token();
        let Token::Number(value, _) = tok.token else {
            return Err(DbError::Syntax("expected seconds after WAIT".into()));
        };
        wait_seconds = Some(
            value
                .parse()
                .map_err(|_| DbError::Syntax("invalid WAIT seconds".into()))?,
        );
    }
    ensure_eof(&mut parser)?;
    Ok(OracleDdlCommand::LockTable {
        tables,
        exclusive,
        wait_seconds,
        nowait,
    })
}

fn parse_oracle_alter_table(tokens: &[TokenWithSpan]) -> Result<Option<OracleDdlCommand>, DbError> {
    let mut parser = new_oracle_parser(tokens.to_vec());
    parser
        .expect_keyword(Keyword::ALTER)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    parser
        .expect_keyword(Keyword::TABLE)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let table_name = parser
        .parse_object_name(false)
        .map_err(|e| DbError::Syntax(e.to_string()))?;

    // Determine remaining tokens by scanning past table_name.
    let mut pos = 2usize;
    while pos < tokens.len() {
        pos += 1;
        if matches!(tokens.get(pos).map(|t| &t.token), Some(Token::Period)) {
            pos += 1;
        } else {
            break;
        }
    }
    let rest = &tokens[pos..];
    if rest.is_empty() {
        return Ok(None);
    }

    // Check which Oracle-specific ALTER TABLE form this is:
    if tok_is_kw(rest.first(), Keyword::ADD)
        && matches!(rest.get(1).map(|t| &t.token), Some(Token::LParen))
    {
        let (inner, after) = extract_parenthesized_slice(rest, 1)?;
        if after != rest.len() {
            return Err(DbError::Syntax("unexpected tokens after ADD (...)".into()));
        }
        let mut ops = Vec::new();
        for item in split_top_level_comma_tokens(&inner) {
            let (cleaned, default_on_null) = strip_oracle_col_modifiers(item)?;
            let mut item_parser = new_oracle_parser(cleaned);
            if let Some(constraint) = item_parser
                .parse_optional_table_constraint()
                .map_err(|e| DbError::Syntax(e.to_string()))?
            {
                ensure_eof(&mut item_parser)?;
                ops.push(OracleAlterTableOp::AddConstraint(constraint));
            } else {
                let column = item_parser
                    .parse_column_def()
                    .map_err(|e| DbError::Syntax(e.to_string()))?;
                ensure_eof(&mut item_parser)?;
                ops.push(OracleAlterTableOp::AddColumn {
                    column,
                    default_on_null,
                });
            }
        }
        return Ok(Some(OracleDdlCommand::AlterTable(OracleAlterTable {
            table_name,
            operations: ops,
        })));
    }

    if tok_is_kw(rest.first(), Keyword::MODIFY) {
        let items = if matches!(rest.get(1).map(|t| &t.token), Some(Token::LParen)) {
            let (inner, after) = extract_parenthesized_slice(rest, 1)?;
            if after != rest.len() {
                return Err(DbError::Syntax(
                    "unexpected tokens after MODIFY (...)".into(),
                ));
            }
            split_top_level_comma_tokens(&inner)
        } else {
            let start = if tok_is_kw(rest.get(1), Keyword::COLUMN) {
                2
            } else {
                1
            };
            vec![rest[start..].to_vec()]
        };
        let mut mods = Vec::with_capacity(items.len());
        for item in items {
            let (cleaned, default_on_null) = strip_oracle_col_modifiers(item)?;
            let mut item_parser = new_oracle_parser(cleaned);
            let col_name = item_parser
                .parse_identifier()
                .map_err(|e| DbError::Syntax(e.to_string()))?;
            // Optional data type: if next token starts a column option or EOF, omit type.
            let next = item_parser.peek_token();
            let starts_option = matches!(next.token, Token::EOF | Token::SemiColon)
                || tok_is_kw(Some(&next), Keyword::NOT)
                || tok_is_kw(Some(&next), Keyword::NULL)
                || tok_is_kw(Some(&next), Keyword::DEFAULT)
                || tok_is_kw(Some(&next), Keyword::CONSTRAINT)
                || tok_is_kw(Some(&next), Keyword::PRIMARY)
                || tok_is_kw(Some(&next), Keyword::UNIQUE)
                || tok_is_kw(Some(&next), Keyword::CHECK)
                || tok_is_kw(Some(&next), Keyword::REFERENCES);
            let data_type = if starts_option {
                None
            } else {
                Some(
                    item_parser
                        .parse_data_type()
                        .map_err(|e| DbError::Syntax(e.to_string()))?,
                )
            };
            let mut options = Vec::new();
            while let Some(opt) = item_parser
                .parse_optional_column_option()
                .map_err(|e| DbError::Syntax(e.to_string()))?
            {
                options.push(ColumnOptionDef {
                    name: None,
                    option: opt,
                });
            }
            ensure_eof(&mut item_parser)?;
            mods.push(OracleModifyColumn {
                name: col_name,
                data_type,
                options,
                default_on_null,
            });
        }
        return Ok(Some(OracleDdlCommand::AlterTable(OracleAlterTable {
            table_name,
            operations: vec![OracleAlterTableOp::ModifyColumns(mods)],
        })));
    }

    if tok_is_kw(rest.first(), Keyword::DROP)
        && matches!(rest.get(1).map(|t| &t.token), Some(Token::LParen))
    {
        let (inner, after) = extract_parenthesized_slice(rest, 1)?;
        let mut columns = Vec::new();
        for item in split_top_level_comma_tokens(&inner) {
            let mut item_parser = new_oracle_parser(item);
            let ident = item_parser
                .parse_identifier()
                .map_err(|e| DbError::Syntax(e.to_string()))?;
            ensure_eof(&mut item_parser)?;
            columns.push(ident);
        }
        if columns.is_empty() {
            return Err(DbError::Syntax(
                "DROP (...) requires at least one column".into(),
            ));
        }
        let cascade = match rest.get(after..) {
            Some([]) => false,
            Some(tail)
                if tail.len() == 2
                    && tok_is_kw(tail.first(), Keyword::CASCADE)
                    && tok_is_word(tail.get(1), "CONSTRAINTS") =>
            {
                true
            }
            Some(tail) if tail.len() == 1 && tok_is_kw(tail.first(), Keyword::CASCADE) => true,
            _ => {
                return Err(DbError::Syntax(
                    "unexpected trailing tokens after DROP (...)".into(),
                ));
            }
        };
        return Ok(Some(OracleDdlCommand::AlterTable(OracleAlterTable {
            table_name,
            operations: vec![OracleAlterTableOp::DropColumns { columns, cascade }],
        })));
    }

    if tok_is_kw(rest.first(), Keyword::ENABLE) || tok_is_word(rest.first(), "DISABLE") {
        let enabled = tok_is_kw(rest.first(), Keyword::ENABLE);
        let mut idx = 1usize;
        let mut validated = None;
        if tok_is_kw(rest.get(idx), Keyword::VALIDATE) {
            validated = Some(true);
            idx += 1;
        } else if tok_is_word(rest.get(idx), "NOVALIDATE") {
            validated = Some(false);
            idx += 1;
        }
        if !tok_is_kw(rest.get(idx), Keyword::CONSTRAINT) {
            return Ok(None);
        }
        idx += 1;
        let Some(name_tok) = rest.get(idx) else {
            return Err(DbError::Syntax(
                "expected constraint name after CONSTRAINT".into(),
            ));
        };
        let mut name_parser = new_oracle_parser(vec![name_tok.clone()]);
        let name = name_parser
            .parse_identifier()
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        idx += 1;
        // Optional CASCADE after DISABLE CONSTRAINT name.
        if tok_is_kw(rest.get(idx), Keyword::CASCADE) {
            idx += 1;
        }
        if idx != rest.len() {
            return Err(DbError::Syntax(
                "unexpected trailing tokens in constraint state statement".into(),
            ));
        }
        let state = ConstraintState {
            enabled,
            validated: validated.unwrap_or(enabled),
            deferrable: false,
            deferred: false,
            rely: false,
        };
        return Ok(Some(OracleDdlCommand::AlterTable(OracleAlterTable {
            table_name,
            operations: vec![OracleAlterTableOp::SetConstraintState { name, state }],
        })));
    }

    if tok_is_kw(rest.first(), Keyword::SET) && tok_is_word(rest.get(1), "UNUSED") {
        let (columns, after) = if matches!(rest.get(2).map(|t| &t.token), Some(Token::LParen)) {
            let (inner, after) = extract_parenthesized_slice(rest, 2)?;
            let mut cols = Vec::new();
            for item in split_top_level_comma_tokens(&inner) {
                let mut item_parser = new_oracle_parser(item);
                let ident = item_parser
                    .parse_identifier()
                    .map_err(|e| DbError::Syntax(e.to_string()))?;
                ensure_eof(&mut item_parser)?;
                cols.push(ident);
            }
            (cols, after)
        } else if tok_is_kw(rest.get(2), Keyword::COLUMN) {
            let Some(col_tok) = rest.get(3) else {
                return Err(DbError::Syntax(
                    "expected column name after SET UNUSED COLUMN".into(),
                ));
            };
            let mut col_parser = new_oracle_parser(vec![col_tok.clone()]);
            let ident = col_parser
                .parse_identifier()
                .map_err(|e| DbError::Syntax(e.to_string()))?;
            (vec![ident], 4)
        } else {
            return Err(DbError::Syntax(
                "expected `(` or `COLUMN` after SET UNUSED".into(),
            ));
        };
        let cascade = match rest.get(after..) {
            Some([]) => false,
            Some(tail)
                if tail.len() == 2
                    && tok_is_kw(tail.first(), Keyword::CASCADE)
                    && tok_is_word(tail.get(1), "CONSTRAINTS") =>
            {
                true
            }
            Some(tail) if tail.len() == 1 && tok_is_kw(tail.first(), Keyword::CASCADE) => true,
            _ => {
                return Err(DbError::Syntax(
                    "unexpected trailing tokens after SET UNUSED".into(),
                ));
            }
        };
        return Ok(Some(OracleDdlCommand::AlterTable(OracleAlterTable {
            table_name,
            operations: vec![OracleAlterTableOp::SetUnusedColumns { columns, cascade }],
        })));
    }

    Ok(None)
}

#[derive(Debug, Clone)]
struct SpanWord {
    start: usize,
    end: usize,
    upper: String,
    quoted: bool,
    lparen: bool,
    rparen: bool,
    comma: bool,
}

fn lex_span_words(sql: &str) -> Vec<SpanWord> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\'' {
                        if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            b'"' => {
                let start = i;
                i += 1;
                let cs = i;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += 1;
                }
                let ce = i;
                i = (i + 1).min(bytes.len());
                out.push(SpanWord {
                    start,
                    end: i,
                    upper: sql[cs..ce].to_string(),
                    quoted: true,
                    lparen: false,
                    rparen: false,
                    comma: false,
                });
            }
            b'-' if i + 1 < bytes.len() && bytes[i + 1] == b'-' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            b'(' | b')' | b',' => {
                out.push(SpanWord {
                    start: i,
                    end: i + 1,
                    upper: String::new(),
                    quoted: false,
                    lparen: bytes[i] == b'(',
                    rparen: bytes[i] == b')',
                    comma: bytes[i] == b',',
                });
                i += 1;
            }
            b if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'#') => {
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'$' | b'#'))
                {
                    i += 1;
                }
                out.push(SpanWord {
                    start,
                    end: i,
                    upper: sql[start..i].to_uppercase(),
                    quoted: false,
                    lparen: false,
                    rparen: false,
                    comma: false,
                });
            }
            _ => i += 1,
        }
    }
    out
}

/// Collect constraint-state suffixes from the depth-1 column/constraint list
/// of a CREATE TABLE statement.
fn collect_constraint_state_hints(
    words: &[SpanWord],
) -> Result<Vec<OracleConstraintStateHint>, DbError> {
    let Some(open) = words.iter().position(|w| w.lparen) else {
        return Ok(Vec::new());
    };
    let mut items: Vec<Vec<SpanWord>> = Vec::new();
    let mut current: Vec<SpanWord> = Vec::new();
    let mut depth = 0usize;
    for w in &words[open..] {
        if w.lparen {
            depth += 1;
            if depth >= 2 {
                current.push(w.clone());
            }
            continue;
        }
        if w.rparen {
            if depth == 1 {
                if !current.is_empty() {
                    items.push(std::mem::take(&mut current));
                }
                break;
            }
            depth = depth.saturating_sub(1);
            current.push(w.clone());
            continue;
        }
        if w.comma && depth == 1 {
            if !current.is_empty() {
                items.push(std::mem::take(&mut current));
            }
            continue;
        }
        if depth >= 1 {
            current.push(w.clone());
        }
    }

    let anchor_keyword = |w: &SpanWord, next: Option<&SpanWord>| -> bool {
        if w.quoted {
            return false;
        }
        matches!(
            w.upper.as_str(),
            "CONSTRAINT" | "PRIMARY" | "UNIQUE" | "CHECK" | "FOREIGN" | "REFERENCES"
        ) || (w.upper == "NOT" && next.is_some_and(|n| !n.quoted && n.upper == "NULL"))
            || w.upper == "NULL"
    };

    struct Anchor {
        kind: OracleConstraintKind,
        name: Option<String>,
        column: Option<String>,
        default_enabled: bool,
        enabled: Option<bool>,
        validated: Option<bool>,
        deferrable: Option<bool>,
        deferred: bool,
        saw_state: bool,
    }

    let mut out = Vec::new();
    for item in items {
        if item.is_empty() {
            continue;
        }
        let first_is_anchor = anchor_keyword(&item[0], item.get(1));
        let (column, start) = if first_is_anchor {
            (None, 0usize)
        } else {
            (Some(item[0].upper.clone()), 1usize)
        };
        let mut pending_name: Option<String> = None;
        let mut anchors: Vec<Anchor> = Vec::new();
        let mut local_depth = 0usize;
        let mut i = start;
        while i < item.len() {
            let w = &item[i];
            if w.lparen {
                local_depth += 1;
                i += 1;
                continue;
            }
            if w.rparen {
                local_depth = local_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            if local_depth > 0 {
                i += 1;
                continue;
            }
            let next = item.get(i + 1);
            if !w.quoted
                && w.upper == "CONSTRAINT"
                && let Some(name) = next
            {
                pending_name = Some(name.upper.clone());
                i += 2;
                continue;
            }
            let mut started = None;
            if !w.quoted {
                if w.upper == "PRIMARY" && next.is_some_and(|n| !n.quoted && n.upper == "KEY") {
                    started = Some((OracleConstraintKind::PrimaryKey, 2usize, true));
                } else if w.upper == "UNIQUE" {
                    started = Some((OracleConstraintKind::Unique, 1usize, true));
                } else if w.upper == "CHECK" {
                    started = Some((OracleConstraintKind::Check, 1usize, true));
                } else if w.upper == "FOREIGN"
                    && next.is_some_and(|n| !n.quoted && n.upper == "KEY")
                {
                    started = Some((OracleConstraintKind::ForeignKey, 2usize, true));
                } else if w.upper == "REFERENCES" {
                    started = Some((OracleConstraintKind::ForeignKey, 1usize, true));
                } else if w.upper == "NOT" && next.is_some_and(|n| !n.quoted && n.upper == "NULL") {
                    started = Some((OracleConstraintKind::NotNull, 2usize, false));
                } else if w.upper == "NULL" {
                    started = Some((OracleConstraintKind::NotNull, 1usize, false));
                }
            }
            if let Some((kind, width, default_enabled)) = started {
                // A column-level REFERENCES after a FOREIGN KEY belongs to the
                // same anchor rather than starting another one.
                if !(kind == OracleConstraintKind::ForeignKey
                    && anchors
                        .last()
                        .is_some_and(|a| a.kind == OracleConstraintKind::ForeignKey))
                {
                    anchors.push(Anchor {
                        kind,
                        name: pending_name.take(),
                        column: column.clone(),
                        default_enabled,
                        enabled: None,
                        validated: None,
                        deferrable: None,
                        deferred: false,
                        saw_state: false,
                    });
                }
                i += width;
                continue;
            }
            if !w.quoted {
                match w.upper.as_str() {
                    "ENABLE" => {
                        if let Some(anchor) = anchors.last_mut() {
                            anchor.enabled = Some(true);
                            anchor.saw_state = true;
                        }
                        i += 1;
                        continue;
                    }
                    "DISABLE" => {
                        if let Some(anchor) = anchors.last_mut() {
                            anchor.enabled = Some(false);
                            anchor.saw_state = true;
                        }
                        i += 1;
                        continue;
                    }
                    "VALIDATE" => {
                        if let Some(anchor) = anchors.last_mut() {
                            anchor.validated = Some(true);
                            anchor.saw_state = true;
                        }
                        i += 1;
                        continue;
                    }
                    "NOVALIDATE" => {
                        if let Some(anchor) = anchors.last_mut() {
                            anchor.validated = Some(false);
                            anchor.saw_state = true;
                        }
                        i += 1;
                        continue;
                    }
                    "DEFERRABLE" => {
                        if let Some(anchor) = anchors.last_mut() {
                            anchor.deferrable = Some(true);
                            anchor.saw_state = true;
                        }
                        i += 1;
                        continue;
                    }
                    "NOT"
                        if next.is_some_and(|n| !n.quoted && n.upper == "DEFERRABLE") =>
                    {
                        if let Some(anchor) = anchors.last_mut() {
                            anchor.deferrable = Some(false);
                            anchor.saw_state = true;
                        }
                        i += 2;
                        continue;
                    }
                    "INITIALLY" if next.is_some_and(|n| !n.quoted && n.upper == "DEFERRED") => {
                        if let Some(anchor) = anchors.last_mut() {
                            anchor.deferred = true;
                            anchor.saw_state = true;
                        }
                        i += 2;
                        continue;
                    }
                    "INITIALLY" if next.is_some_and(|n| !n.quoted && n.upper == "IMMEDIATE") => {
                        if let Some(anchor) = anchors.last_mut() {
                            anchor.deferred = false;
                            anchor.saw_state = true;
                        }
                        i += 2;
                        continue;
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        for anchor in anchors {
            if !anchor.saw_state {
                continue;
            }
            if anchor.kind == OracleConstraintKind::NotNull {
                if anchor.enabled == Some(false) && anchor.name.is_some() {
                    return Err(DbError::Unsupported(
                        "named NOT NULL constraint state `DISABLE` is not supported".into(),
                    ));
                }
                continue;
            }
            if anchor.deferrable == Some(false) && anchor.deferred {
                return Err(DbError::Rule(
                    trixdb_core::Rule::ConstraintNotDeferrable,
                ));
            }
            if anchor.deferred {
                return Err(DbError::Unsupported(
                    "INITIALLY DEFERRED constraints are not supported".into(),
                ));
            }
            let enabled = anchor.enabled.unwrap_or(anchor.default_enabled);
            let validated = if !enabled {
                false
            } else {
                anchor.validated.unwrap_or(true)
            };
            out.push(OracleConstraintStateHint {
                kind: anchor.kind,
                name: anchor.name,
                column: anchor.column,
                state: ConstraintState {
                    enabled,
                    validated,
                    deferrable: anchor.deferrable.unwrap_or(false),
                    deferred: false,
                    rely: false,
                },
            });
        }
    }
    Ok(out)
}

/// Preprocess Oracle `CREATE [GLOBAL TEMPORARY] TABLE` clauses that
/// `sqlparser` 0.62 cannot parse natively:
/// - `DEFAULT ON NULL <expr>` (blanking `ON NULL` and recording column names)
/// - `GENERATED BY DEFAULT ON NULL AS IDENTITY` (blanking `ON NULL` and recording column names)
/// - Benign trailing Oracle physical storage clauses (`TABLESPACE ...`,
///   `PCTFREE ...`, `PCTUSED ...`, `INITRANS ...`, `MAXTRANS ...`,
///   `STORAGE (...)`, `LOGGING`/`NOLOGGING`, `PARALLEL [n]`/`NOPARALLEL`,
///   `SEGMENT CREATION IMMEDIATE|DEFERRED`, `CACHE`/`NOCACHE`,
///   `COMPRESS`/`NOCOMPRESS`, `ROWDEPENDENCIES`/`NOROWDEPENDENCIES`,
///   `MONITORING`/`NOMONITORING`).
pub fn preprocess_oracle_ddl(sql: &str) -> Result<Option<PreprocessedOracleDdl>, DbError> {
    let words = lex_span_words(sql);
    let kw = |idx: usize, expected: &str| {
        words
            .get(idx)
            .is_some_and(|w| !w.quoted && w.upper == expected)
    };
    if !kw(0, "CREATE") {
        return Ok(None);
    }
    let is_create_table = kw(1, "TABLE")
        || (kw(1, "GLOBAL") && kw(2, "TEMPORARY") && kw(3, "TABLE"))
        || (kw(1, "TEMPORARY") && kw(2, "TABLE"));
    if !is_create_table {
        return Ok(None);
    }

    let mut bytes = sql.as_bytes().to_vec();
    let mut hints = OracleCreateHints {
        constraint_states: collect_constraint_state_hints(&words)?,
        ..OracleCreateHints::default()
    };
    let mut changed = !hints.constraint_states.is_empty();

    // Track column name at start of each depth-1 item for DEFAULT ON NULL /
    // GENERATED BY DEFAULT ON NULL AS IDENTITY.
    let mut depth = 0i32;
    let mut current_col: Option<String> = None;
    let mut at_item_start = false;
    let mut first_rparen_at_depth0_idx: Option<usize> = None;

    let mut i = 0usize;
    while i < words.len() {
        let w = &words[i];
        if w.lparen {
            depth += 1;
            if depth == 1 {
                at_item_start = true;
                current_col = None;
            }
            i += 1;
            continue;
        }
        if w.rparen {
            depth -= 1;
            if depth == 0 && first_rparen_at_depth0_idx.is_none() {
                first_rparen_at_depth0_idx = Some(i);
            }
            i += 1;
            continue;
        }
        if depth == 1 && w.comma {
            at_item_start = true;
            current_col = None;
            i += 1;
            continue;
        }
        if depth == 1 && at_item_start {
            at_item_start = false;
            if !w.quoted
                && matches!(
                    w.upper.as_str(),
                    "CONSTRAINT" | "PRIMARY" | "UNIQUE" | "CHECK" | "FOREIGN"
                )
            {
                current_col = None;
            } else {
                current_col = Some(w.upper.clone());
            }
        }
        if depth == 1 && !w.quoted {
            let blank = |bytes: &mut [u8], start: usize, end: usize| {
                for byte in bytes.iter_mut().take(end).skip(start) {
                    *byte = b' ';
                }
            };
            if w.upper == "DEFERRABLE" {
                blank(&mut bytes, w.start, w.end);
                changed = true;
                i += 1;
                continue;
            }
            if w.upper == "NOT" && kw(i + 1, "DEFERRABLE") {
                blank(&mut bytes, w.start, words[i + 1].end);
                changed = true;
                i += 2;
                continue;
            }
            if w.upper == "INITIALLY"
                && (kw(i + 1, "DEFERRED") || kw(i + 1, "IMMEDIATE"))
            {
                blank(&mut bytes, w.start, words[i + 1].end);
                changed = true;
                i += 2;
                continue;
            }
        }
        if depth == 1 && !w.quoted && w.upper == "DEFAULT" && kw(i + 1, "ON") && kw(i + 2, "NULL") {
            // Distinguish `GENERATED BY DEFAULT ON NULL AS IDENTITY` from `DEFAULT ON NULL <expr>`.
            let is_identity = i >= 2 && kw(i - 2, "GENERATED") && kw(i - 1, "BY");
            let span_start = words[i + 1].start;
            let span_end = words[i + 2].end;
            for b in &mut bytes[span_start..span_end] {
                *b = b' ';
            }
            changed = true;
            if let Some(col) = &current_col {
                if is_identity {
                    hints.identity_on_null_columns.push(col.clone());
                } else {
                    hints.default_on_null_columns.push(col.clone());
                }
            }
            i += 3;
            continue;
        }
        i += 1;
    }

    // Strip benign Oracle physical storage clauses at depth 0 after the
    // column-definition `)` (or before `AS SELECT`).
    if let Some(rp_idx) = first_rparen_at_depth0_idx {
        let mut j = rp_idx + 1;
        while j < words.len() {
            let w = &words[j];
            if w.quoted {
                j += 1;
                continue;
            }
            if w.upper == "AS" || w.upper == "SELECT" || w.upper == "PARTITION" || w.upper == "ON" {
                if w.upper == "ON" && kw(j + 1, "COMMIT") {
                    j += 2;
                    if kw(j, "PRESERVE") || kw(j, "DELETE") {
                        j += 1;
                    }
                    if kw(j, "ROWS") {
                        j += 1;
                    }
                    continue;
                }
                break;
            }
            let blank_span = |bytes: &mut [u8], from_idx: usize, to_idx: usize| {
                let s = words[from_idx].start;
                let e = words[to_idx].end;
                for b in &mut bytes[s..e] {
                    *b = b' ';
                }
            };
            match w.upper.as_str() {
                "TABLESPACE" | "PCTFREE" | "PCTUSED" | "INITRANS" | "MAXTRANS" => {
                    if j + 1 < words.len() {
                        blank_span(&mut bytes, j, j + 1);
                        changed = true;
                        j += 2;
                        continue;
                    }
                }
                "STORAGE" => {
                    if words.get(j + 1).is_some_and(|n| n.lparen) {
                        let mut k = j + 2;
                        let mut d = 1usize;
                        while k < words.len() && d > 0 {
                            if words[k].lparen {
                                d += 1;
                            } else if words[k].rparen {
                                d -= 1;
                            }
                            if d == 0 {
                                break;
                            }
                            k += 1;
                        }
                        if d == 0 {
                            blank_span(&mut bytes, j, k);
                            changed = true;
                            j = k + 1;
                            continue;
                        }
                    }
                }
                "SEGMENT" => {
                    if kw(j + 1, "CREATION") && (kw(j + 2, "IMMEDIATE") || kw(j + 2, "DEFERRED")) {
                        blank_span(&mut bytes, j, j + 2);
                        changed = true;
                        j += 3;
                        continue;
                    }
                }
                "PARALLEL" => {
                    if words
                        .get(j + 1)
                        .is_some_and(|n| !n.quoted && n.upper.bytes().all(|b| b.is_ascii_digit()))
                    {
                        blank_span(&mut bytes, j, j + 1);
                        changed = true;
                        j += 2;
                        continue;
                    }
                    blank_span(&mut bytes, j, j);
                    changed = true;
                    j += 1;
                    continue;
                }
                "LOGGING" | "NOLOGGING" | "NOPARALLEL" | "CACHE" | "NOCACHE" | "COMPRESS"
                | "NOCOMPRESS" | "ROWDEPENDENCIES" | "NOROWDEPENDENCIES" | "MONITORING"
                | "NOMONITORING" => {
                    blank_span(&mut bytes, j, j);
                    changed = true;
                    j += 1;
                    continue;
                }
                _ => {}
            }
            j += 1;
        }
    }

    if !changed {
        return Ok(None);
    }
    let rewritten = String::from_utf8(bytes)
        .map_err(|_| DbError::Internal("Oracle DDL preprocessing produced invalid UTF-8".into()))?;
    Ok(Some(PreprocessedOracleDdl {
        sql: rewritten,
        hints,
    }))
}

//! The block parser: statement boundaries, declarations, scopes, control flow
//! and the rules MySQL checks when the code is created.

use std::sync::Arc;

use sqlparser::ast::{ColumnDef as AstColumn, Ident};
use sqlparser::tokenizer::Token;
use trixdb_catalog::ColumnDef;
use trixdb_compiler_port::{Statement, TriggerEvent};
use trixdb_core::{DataType, DbError, Value};

use super::lex::{Cursor, syntax_error};
use super::program::*;
use super::raise;
use super::sql::{self, Names};
use crate::dialect::mysql::statement::MysqlStatement;

/// Turns the SQL of a body into statements the engine runs.
pub trait StatementCompiler {
    /// The SQL mode the body was written under.
    fn modes(&self) -> trixdb_core::SqlModes;
    /// A statement that reads no name of the body.
    fn text(&self, sql: &str) -> Result<Arc<Statement>, DbError>;
    /// A parsed statement whose placeholders are the body's names.
    fn tree(&self, parsed: MysqlStatement, source: &str) -> Result<Arc<Statement>, DbError>;
    /// Check that a `SET` target names a system variable the build knows.
    fn validate_system_variable(&self, _name: &str) -> Result<(), DbError> {
        Ok(())
    }
}

/// What the code belongs to, which decides what it may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Procedure,
    Function,
    Trigger {
        event: TriggerEvent,
        before: bool,
    },
    Event,
    /// One statement sent by the client.
    Client,
}

impl Kind {
    /// The word for code that runs inside a statement, which may neither
    /// return result sets nor commit.
    fn nested(self) -> Option<&'static str> {
        match self {
            Self::Function => Some("function"),
            Self::Trigger { .. } => Some("trigger"),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Scope {
    variables: Vec<(String, usize)>,
    conditions: Vec<(String, ConditionValue)>,
    cursors: Vec<(String, usize)>,
}

struct Label {
    name: String,
    id: usize,
    loops: bool,
}

pub struct BodyParser<'a> {
    pub cursor: Cursor<'a>,
    compiler: &'a dyn StatementCompiler,
    kind: Kind,
    scopes: Vec<Scope>,
    labels: Vec<Label>,
    locals: Vec<Option<Local>>,
    cursors: Vec<(String, Sql)>,
    next_id: usize,
    returns: bool,
    depth: usize,
    /// The `NEW` (true) and `OLD` columns the body names.
    row_columns: std::cell::RefCell<Vec<(bool, String)>>,
    /// The target table's column domains, by upper-cased column name.
    row_types: std::collections::HashMap<String, DataType>,
}

/// Blocks nested deeper than this are refused, like expressions are.
const MAX_BLOCK_DEPTH: usize = 100;

impl Names for BodyParser<'_> {
    fn local(&self, name: &str) -> Option<(usize, Option<DataType>)> {
        let slot = self.slot(name)?;
        let data_type = self.locals[slot]
            .as_ref()
            .map(|local| local.data_type.clone());
        Some((slot, data_type))
    }

    fn row_column(&self, row: &str, column: &str) -> Option<Result<Read, DbError>> {
        let Kind::Trigger { event, .. } = self.kind else {
            return None;
        };
        let read = row_image(event, row, column)?;
        if let Ok(read @ (Read::New(name) | Read::Old(name))) = &read {
            let used = (matches!(read, Read::New(_)), name.clone());
            let mut known = self.row_columns.borrow_mut();
            if !known.contains(&used) {
                known.push(used);
            }
        }
        Some(read)
    }

    fn row_column_type(&self, _row: &str, column: &str) -> Option<DataType> {
        self.row_types.get(&column.to_uppercase()).cloned()
    }
}

/// The operand of a simple `CASE`, read from the slot it was evaluated into.
struct WithOperand<'p, 'a>(&'p BodyParser<'a>, usize);

const OPERAND: &str = "@operand";

impl Names for WithOperand<'_, '_> {
    fn local(&self, name: &str) -> Option<(usize, Option<DataType>)> {
        if name == OPERAND {
            Some((self.1, None))
        } else {
            self.0.local(name)
        }
    }

    fn row_column(&self, row: &str, column: &str) -> Option<Result<Read, DbError>> {
        self.0.row_column(row, column)
    }

    fn row_column_type(&self, row: &str, column: &str) -> Option<DataType> {
        self.0.row_column_type(row, column)
    }
}

/// `OLD.column` or `NEW.column`, if the event has that row.
fn row_image(event: TriggerEvent, row: &str, column: &str) -> Option<Result<Read, DbError>> {
    let key = column.to_uppercase();
    if row.eq_ignore_ascii_case("NEW") {
        Some(if event == TriggerEvent::Delete {
            Err(raise::no_old_new("NEW", event.as_str()))
        } else {
            Ok(Read::New(key))
        })
    } else if row.eq_ignore_ascii_case("OLD") {
        Some(if event == TriggerEvent::Insert {
            Err(raise::no_old_new("OLD", event.as_str()))
        } else {
            Ok(Read::Old(key))
        })
    } else {
        None
    }
}

fn find<'n, T>(list: &'n [(String, T)], name: &str) -> Option<&'n T> {
    list.iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
}

fn at_semicolon(cursor: &Cursor<'_>) -> bool {
    cursor.peek() == Some(&Token::SemiColon)
}

fn at_list_end(cursor: &Cursor<'_>) -> bool {
    matches!(cursor.peek(), Some(Token::SemiColon | Token::Comma))
}

/// Programs and scopes.
impl<'a> BodyParser<'a> {
    pub fn new(cursor: Cursor<'a>, compiler: &'a dyn StatementCompiler, kind: Kind) -> Self {
        Self {
            cursor,
            compiler,
            kind,
            scopes: vec![Scope::default()],
            labels: Vec::new(),
            locals: Vec::new(),
            cursors: Vec::new(),
            next_id: 0,
            returns: false,
            depth: 0,
            row_columns: Default::default(),
            row_types: Default::default(),
        }
    }

    /// Give `NEW` and `OLD` reads the target columns' domains.
    pub fn set_row_columns(&mut self, columns: Option<&[ColumnDef]>) {
        if let Some(columns) = columns {
            self.row_types = columns
                .iter()
                .filter(|column| !column.hidden)
                .map(|column| (column.name.to_uppercase(), column.data_type.clone()))
                .collect();
        }
    }

    pub fn finish(
        self,
        parameters: Vec<Parameter>,
        returns: Option<Local>,
        body: Vec<Stmt>,
    ) -> Program {
        Program {
            parameters,
            returns,
            locals: self.locals,
            cursors: self.cursors,
            row_columns: self.row_columns.into_inner(),
            body,
        }
    }

    /// Whether the statement is `SET` of several user variables, which no
    /// session statement covers.
    pub fn sets_several(&self) -> bool {
        let mut depth = 0i32;
        let mut targets = 1;
        for (at, lexeme) in self.cursor.lexemes.iter().enumerate().skip(1) {
            let at_target =
                at == 1 || (depth == 0 && self.cursor.lexemes[at - 1].token == Token::Comma);
            match &lexeme.token {
                Token::LParen => depth += 1,
                Token::RParen => depth -= 1,
                Token::Comma if depth == 0 => targets += 1,
                Token::Word(word)
                    if at_target
                        && (!word.value.starts_with('@') || word.value.starts_with("@@")) =>
                {
                    return false;
                }
                _ => {}
            }
        }
        targets > 1
    }

    /// Whether the body holds a `RETURN`.
    pub fn has_return(&self) -> bool {
        self.returns
    }

    fn scope(&mut self) -> &mut Scope {
        self.scopes.last_mut().expect("a scope is open")
    }

    fn slot(&self, name: &str) -> Option<usize> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| find(&scope.variables, name).copied())
    }

    fn cursor_slot(&self, name: &str) -> Result<usize, DbError> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| find(&scope.cursors, name).copied())
            .ok_or_else(|| raise::undefined_cursor(name))
    }

    fn condition(&self, name: &str) -> Result<ConditionValue, DbError> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| find(&scope.conditions, name).cloned())
            .ok_or_else(|| raise::undefined_condition(name))
    }

    fn new_local(&mut self, local: Option<Local>) -> usize {
        self.locals.push(local);
        self.locals.len() - 1
    }

    /// Declare `name` in the innermost scope.
    pub fn declare(&mut self, name: &str, local: Local, parameter: bool) -> Result<usize, DbError> {
        if find(&self.scope().variables, name).is_some() {
            return Err(if parameter {
                raise::duplicate_parameter(name)
            } else {
                raise::duplicate_variable(name)
            });
        }
        let slot = self.new_local(Some(local));
        self.scope().variables.push((name.to_string(), slot));
        Ok(slot)
    }

    /// A declared type with its character set and collation, as a local named
    /// `name`.
    pub fn declared_type(&mut self, name: &str) -> Result<Local, DbError> {
        let tokens: Vec<Token> = self.cursor.lexemes[self.cursor.at..]
            .iter()
            .take(1024)
            .map(|lexeme| lexeme.token.clone())
            .collect();
        let mut parser =
            sqlparser::parser::Parser::new(crate::dialect::mysql::lexical::grammar(self.compiler.modes()))
                .with_tokens(tokens);
        let data_type = parser.parse_data_type().map_err(|_| self.cursor.error())?;
        self.cursor.at += parser.index();
        loop {
            if self.cursor.take_words(&["CHARACTER", "SET"])
                || self.cursor.take_word("CHARSET")
                || self.cursor.take_word("COLLATE")
            {
                self.cursor.name()?;
            } else if !(self.cursor.take_word("BINARY")
                || self.cursor.take_word("ASCII")
                || self.cursor.take_word("UNICODE"))
            {
                break;
            }
        }
        let spec = crate::dialect::mysql::table::column(&AstColumn {
            name: Ident::with_quote('`', name),
            data_type,
            options: Vec::new(),
        })?;
        let data_type = spec
            .data_type
            .ok_or_else(|| DbError::Internal("a declaration without a type".into()))?;
        let mut local = ColumnDef::visible(name.to_uppercase(), data_type, true)?;
        local.spelling = name.to_string();
        local.set_declared(spec.declared_type.unwrap_or_default())?;
        Ok(local)
    }
}

/// SQL and expressions.
impl BodyParser<'_> {
    fn embedded(
        &self,
        (parsed, reads): (MysqlStatement, Vec<Read>),
        source: &str,
    ) -> Result<Sql, DbError> {
        if self.kind != Kind::Client && reads.iter().any(|read| matches!(read, Read::Bind(_))) {
            return Err(syntax_error(source, source.find('?').unwrap_or(0)));
        }
        Ok(Sql {
            statement: self.compiler.tree(parsed, source)?,
            reads,
        })
    }

    fn read_of(&self, token: &Token) -> Option<Read> {
        match token {
            Token::Word(word) => self.slot(&word.value).map(Read::Local),
            _ => None,
        }
    }

    /// The text of the tokens `from..to`.
    fn text(&self, from: usize, to: usize) -> &str {
        match (self.cursor.lexemes.get(from), to.checked_sub(1)) {
            (Some(first), Some(last)) if last >= from => {
                &self.cursor.text[first.start..self.cursor.lexemes[last].end]
            }
            _ => "",
        }
    }

    /// The expression up to the first top-level token `stop` accepts.
    fn expression(&mut self, stop: impl Fn(&Cursor<'_>) -> bool) -> Result<Expr, DbError> {
        let from = self.cursor.at;
        self.cursor.skip_until(stop);
        self.expression_between(from, self.cursor.at)
    }

    fn expression_between(&self, from: usize, to: usize) -> Result<Expr, DbError> {
        if from >= to {
            return Err(self.cursor.error());
        }
        match &self.cursor.lexemes[from..to] {
            [only] => match &only.token {
                Token::Number(digits, _) => {
                    if let Ok(value) = digits.parse::<i64>() {
                        return Ok(Expr::Literal(Value::Int64(value)));
                    }
                }
                Token::Word(word)
                    if word.quote_style.is_none() && word.value.eq_ignore_ascii_case("NULL") =>
                {
                    return Ok(Expr::Literal(Value::Null));
                }
                token => {
                    if let Some(read) = self.read_of(token) {
                        return Ok(Expr::Read(read));
                    }
                }
            },
            [row, dot, column] if dot.token == Token::Period => {
                if let (Token::Word(row), Token::Word(column)) = (&row.token, &column.token)
                    && let Some(read) = self.row_column(&row.value, &column.value)
                {
                    return read.map(Expr::Read);
                }
            }
            _ => {}
        }
        let text = self.text(from, to);
        self.embedded(sql::expression(text, self.compiler.modes(), self)?, text)
            .map(Expr::Query)
    }

    /// A plain SQL statement up to its semicolon.
    fn sql_statement(&mut self) -> Result<Stmt, DbError> {
        let first = self.cursor.word_at(0).unwrap_or_default();
        let second = self.cursor.word_at(1).unwrap_or_default();
        let starts_query = matches!(first.as_str(), "SELECT" | "WITH" | "VALUES" | "TABLE")
            || self.cursor.peek() == Some(&Token::LParen);
        if self.kind != Kind::Client {
            refuse_in_stored_code(&first, &second)?;
        }
        let from = self.cursor.at;
        self.cursor.skip_until(at_semicolon);
        let to = self.cursor.at;
        if from == to {
            return Err(self.cursor.error());
        }
        if starts_query && let Some(stmt) = self.select_into(from, to)? {
            return Ok(stmt);
        }
        let text = self.text(from, to);
        let parsed = if starts_query
            || matches!(first.as_str(), "INSERT" | "UPDATE" | "DELETE" | "REPLACE")
        {
            self.embedded(sql::statement(text, self.compiler.modes(), self)?, text)?
        } else {
            Sql {
                statement: self.compiler.text(text)?,
                reads: Vec::new(),
            }
        };
        if let Some(nested) = self.kind.nested() {
            let class = &parsed.statement.class;
            if class.query || matches!(first.as_str(), "SHOW" | "EXPLAIN" | "DESCRIBE" | "DESC") {
                return Err(raise::no_result_set(nested));
            }
            let temporary = second == "TEMPORARY";
            if (class.ddl && !temporary) || (class.tx_control && first != "SAVEPOINT") {
                return Err(raise::commit_not_allowed());
            }
        }
        Ok(Stmt::Sql(parsed))
    }

    /// `SELECT ... INTO target, ...` wherever the clause stands.
    fn select_into(&self, from: usize, to: usize) -> Result<Option<Stmt>, DbError> {
        let mut depth = 0usize;
        let into = (from..to).find(|at| match &self.cursor.lexemes[*at].token {
            Token::LParen => {
                depth += 1;
                false
            }
            Token::RParen => {
                depth = depth.saturating_sub(1);
                false
            }
            Token::Word(word) => {
                depth == 0 && word.quote_style.is_none() && word.value.eq_ignore_ascii_case("INTO")
            }
            _ => false,
        });
        let Some(into) = into else {
            return Ok(None);
        };
        let mut cursor = Cursor {
            at: into + 1,
            lexemes: &self.cursor.lexemes[..to],
            text: self.cursor.text,
        };
        if cursor.is_word(0, "OUTFILE") || cursor.is_word(0, "DUMPFILE") {
            return Ok(None);
        }
        let mut targets = Vec::new();
        loop {
            targets.push(self.variable_target(&mut cursor)?);
            if !cursor.take(&Token::Comma) {
                break;
            }
        }
        let start = self.cursor.lexemes[from].start;
        let text = sql::without(
            self.text(from, to),
            self.cursor.lexemes[into].start - start,
            self.cursor.lexemes[cursor.at - 1].end - start,
        );
        Ok(Some(Stmt::SelectInto {
            query: self.embedded(sql::statement(&text, self.compiler.modes(), self)?, &text)?,
            targets,
        }))
    }

    /// A local variable or `@name`.
    fn variable_target(&self, cursor: &mut Cursor<'_>) -> Result<Target, DbError> {
        if let Some(name) = user_variable(cursor) {
            return Ok(Target::User(name));
        }
        let name = cursor.name()?;
        self.slot(&name)
            .map(Target::Local)
            .ok_or_else(|| raise::undeclared_variable(&name))
    }
}

fn refuse_in_stored_code(first: &str, second: &str) -> Result<(), DbError> {
    Err(match (first, second) {
        ("USE", _) => raise::not_allowed("USE"),
        ("LOCK" | "UNLOCK", _) => raise::not_allowed(first),
        ("LOAD", _) => raise::not_allowed("LOAD DATA"),
        ("ALTER", "VIEW") => raise::not_allowed("ALTER VIEW"),
        ("CREATE", "PROCEDURE" | "FUNCTION" | "TRIGGER") => raise::no_recursive_create(second),
        _ => return Ok(()),
    })
}

/// Statements and control flow.
impl BodyParser<'_> {
    /// Statements up to one of `ends`, which is left to the caller.
    fn statements(&mut self, ends: &[&str]) -> Result<Vec<Stmt>, DbError> {
        let mut found = Vec::new();
        loop {
            if self.cursor.done() {
                return Err(self.cursor.error());
            }
            if ends.iter().any(|end| self.cursor.is_word(0, end)) {
                return Ok(found);
            }
            found.push(self.statement()?);
            self.cursor.expect(&Token::SemiColon)?;
        }
    }

    fn non_empty(&mut self, ends: &[&str]) -> Result<Vec<Stmt>, DbError> {
        let body = self.statements(ends)?;
        if body.is_empty() {
            return Err(self.cursor.error());
        }
        Ok(body)
    }

    pub fn statement(&mut self) -> Result<Stmt, DbError> {
        self.depth += 1;
        if self.depth > MAX_BLOCK_DEPTH {
            return Err(crate::frontend::shape::too_deep());
        }
        let parsed = self.statement_inner();
        self.depth -= 1;
        parsed
    }

    fn statement_inner(&mut self) -> Result<Stmt, DbError> {
        let stored = self.kind != Kind::Client;
        if stored
            && self.cursor.peek_at(1) == Some(&Token::Colon)
            && matches!(self.cursor.peek(), Some(Token::Word(_)))
        {
            return self.labelled();
        }
        let Some(word) = self.cursor.word_at(0) else {
            return self.sql_statement();
        };
        match word.as_str() {
            "BEGIN" if stored => self.block(None),
            "LOOP" | "WHILE" | "REPEAT" if stored => self.repeated(None),
            "IF" if stored => self.if_statement(),
            "CASE" if stored => self.case_statement(),
            "LEAVE" | "ITERATE" if stored => self.jump(&word),
            "RETURN" if stored => {
                if self.kind != Kind::Function {
                    return Err(raise::return_outside_function());
                }
                self.cursor.at += 1;
                self.returns = true;
                self.expression(at_semicolon).map(Stmt::Return)
            }
            "OPEN" if stored => {
                self.cursor.at += 1;
                let name = self.cursor.name()?;
                self.cursor_slot(&name).map(Stmt::Open)
            }
            "CLOSE" if stored => {
                self.cursor.at += 1;
                let name = self.cursor.name()?;
                self.cursor_slot(&name).map(Stmt::Close)
            }
            "FETCH" if stored => self.fetch(),
            "SET" => self.set(),
            "CALL" => self.call(),
            "SIGNAL" => {
                self.cursor.at += 1;
                self.signal(true).map(Stmt::Signal)
            }
            "RESIGNAL" => {
                self.cursor.at += 1;
                self.signal(false).map(Stmt::Resignal)
            }
            "GET" => self.get_diagnostics(),
            "PREPARE" | "EXECUTE" | "DEALLOCATE" => self.dynamic(&word),
            "DROP" if self.cursor.is_word(1, "PREPARE") => self.dynamic(&word),
            "DECLARE" => Err(self.cursor.error()),
            _ => self.sql_statement(),
        }
    }

    fn labelled(&mut self) -> Result<Stmt, DbError> {
        let name = self.cursor.name()?;
        self.cursor.at += 1;
        if self
            .labels
            .iter()
            .any(|label| label.name.eq_ignore_ascii_case(&name))
        {
            return Err(raise::label_redefined(&name));
        }
        match self.cursor.word_at(0).as_deref() {
            Some("BEGIN") => self.block(Some(name)),
            Some("LOOP" | "WHILE" | "REPEAT") => self.repeated(Some(name)),
            _ => Err(self.cursor.error()),
        }
    }

    fn id(&mut self) -> usize {
        self.next_id += 1;
        self.next_id
    }

    /// The label after `END`, which has to repeat the opening one.
    fn end_label(&mut self, label: Option<&str>) -> Result<(), DbError> {
        if !matches!(self.cursor.peek(), Some(Token::Word(_))) {
            return Ok(());
        }
        let Some(label) = label else {
            return Err(self.cursor.error());
        };
        let name = self.cursor.name()?;
        if name.eq_ignore_ascii_case(label) {
            Ok(())
        } else {
            Err(raise::end_label_mismatch(&name))
        }
    }

    fn block(&mut self, label: Option<String>) -> Result<Stmt, DbError> {
        self.cursor.expect_word("BEGIN")?;
        let id = self.id();
        if let Some(name) = &label {
            self.labels.push(Label {
                name: name.clone(),
                id,
                loops: false,
            });
        }
        self.scopes.push(Scope::default());
        let mut block = Block {
            id,
            locals: Vec::new(),
            cursors: Vec::new(),
            handlers: Vec::new(),
            body: Vec::new(),
        };
        while self.cursor.take_word("DECLARE") {
            self.declaration(&mut block)?;
            self.cursor.expect(&Token::SemiColon)?;
        }
        block.body = self.statements(&["END"])?;
        self.cursor.expect_word("END")?;
        self.scopes.pop();
        if label.is_some() {
            self.labels.pop();
        }
        self.end_label(label.as_deref())?;
        Ok(Stmt::Block(block))
    }

    fn if_statement(&mut self) -> Result<Stmt, DbError> {
        let mut arms = Vec::new();
        let mut otherwise = Vec::new();
        self.cursor.expect_word("IF")?;
        loop {
            let condition = self.expression(|cursor| cursor.is_word(0, "THEN"))?;
            self.cursor.expect_word("THEN")?;
            arms.push((condition, self.non_empty(&["ELSEIF", "ELSE", "END"])?));
            if self.cursor.take_word("ELSEIF") {
                continue;
            }
            if self.cursor.take_word("ELSE") {
                otherwise = self.non_empty(&["END"])?;
            }
            break;
        }
        self.cursor.expect_word("END")?;
        self.cursor.expect_word("IF")?;
        Ok(Stmt::If { arms, otherwise })
    }

    fn case_statement(&mut self) -> Result<Stmt, DbError> {
        self.cursor.expect_word("CASE")?;
        let operand = if self.cursor.is_word(0, "WHEN") {
            None
        } else {
            let operand = self.expression(|cursor| cursor.is_word(0, "WHEN"))?;
            Some((self.new_local(None), operand))
        };
        let mut arms = Vec::new();
        while self.cursor.take_word("WHEN") {
            let from = self.cursor.at;
            self.cursor.skip_until(|cursor| cursor.is_word(0, "THEN"));
            let condition = match &operand {
                None => self.expression_between(from, self.cursor.at)?,
                Some((slot, _)) => {
                    let value = self.text(from, self.cursor.at);
                    if value.is_empty() {
                        return Err(self.cursor.error());
                    }
                    let text = format!("`{OPERAND}` = ({value})");
                    self.embedded(
                        sql::expression(&text, self.compiler.modes(), &WithOperand(self, *slot))?,
                        &text,
                    )
                    .map(Expr::Query)?
                }
            };
            self.cursor.expect_word("THEN")?;
            arms.push((condition, self.non_empty(&["WHEN", "ELSE", "END"])?));
        }
        if arms.is_empty() {
            return Err(self.cursor.error());
        }
        let otherwise = if self.cursor.take_word("ELSE") {
            Some(self.non_empty(&["END"])?)
        } else {
            None
        };
        self.cursor.expect_word("END")?;
        self.cursor.expect_word("CASE")?;
        Ok(Stmt::Case {
            operand,
            arms,
            otherwise,
        })
    }

    fn repeated(&mut self, label: Option<String>) -> Result<Stmt, DbError> {
        let id = self.id();
        self.labels.push(Label {
            name: label.clone().unwrap_or_default(),
            id,
            loops: true,
        });
        let stmt = if self.cursor.take_word("LOOP") {
            let body = self.non_empty(&["END"])?;
            self.cursor.expect_word("END")?;
            self.cursor.expect_word("LOOP")?;
            Stmt::Loop { id, body }
        } else if self.cursor.take_word("WHILE") {
            let condition = self.expression(|cursor| cursor.is_word(0, "DO"))?;
            self.cursor.expect_word("DO")?;
            let body = self.non_empty(&["END"])?;
            self.cursor.expect_word("END")?;
            self.cursor.expect_word("WHILE")?;
            Stmt::While {
                id,
                condition,
                body,
            }
        } else {
            self.cursor.expect_word("REPEAT")?;
            let body = self.non_empty(&["UNTIL"])?;
            self.cursor.expect_word("UNTIL")?;
            let until =
                self.expression(|cursor| cursor.is_word(0, "END") && cursor.is_word(1, "REPEAT"))?;
            self.cursor.expect_word("END")?;
            self.cursor.expect_word("REPEAT")?;
            Stmt::Repeat { id, body, until }
        };
        self.labels.pop();
        self.end_label(label.as_deref())?;
        Ok(stmt)
    }

    fn jump(&mut self, verb: &str) -> Result<Stmt, DbError> {
        self.cursor.at += 1;
        let name = self.cursor.name()?;
        let leave = verb == "LEAVE";
        self.labels
            .iter()
            .rev()
            .find(|label| label.name.eq_ignore_ascii_case(&name) && (leave || label.loops))
            .map(|label| {
                if leave {
                    Stmt::Leave(label.id)
                } else {
                    Stmt::Iterate(label.id)
                }
            })
            .ok_or_else(|| raise::label_mismatch(verb, &name))
    }

    fn fetch(&mut self) -> Result<Stmt, DbError> {
        self.cursor.expect_word("FETCH")?;
        if self.cursor.take_word("NEXT") {
            self.cursor.expect_word("FROM")?;
        } else {
            self.cursor.take_word("FROM");
        }
        let name = self.cursor.name()?;
        let cursor = self.cursor_slot(&name)?;
        self.cursor.expect_word("INTO")?;
        let mut targets = Vec::new();
        loop {
            let name = self.cursor.name()?;
            targets.push(
                self.slot(&name)
                    .ok_or_else(|| raise::undeclared_variable(&name))?,
            );
            if !self.cursor.take(&Token::Comma) {
                return Ok(Stmt::Fetch { cursor, targets });
            }
        }
    }
}

/// Declarations.
impl BodyParser<'_> {
    fn declaration(&mut self, block: &mut Block) -> Result<(), DbError> {
        if self.cursor.is_word(1, "HANDLER") {
            let exits = if self.cursor.take_word("EXIT") {
                true
            } else {
                self.cursor.expect_word("CONTINUE")?;
                false
            };
            self.cursor.at += 1;
            let handler = self.handler(exits, block)?;
            block.handlers.push(handler);
            return Ok(());
        }
        if self.cursor.is_word(1, "CONDITION") {
            let name = self.cursor.name()?;
            self.cursor.at += 1;
            self.cursor.expect_word("FOR")?;
            let value = self.condition_value(false)?;
            if !block.cursors.is_empty() || !block.handlers.is_empty() {
                return Err(raise::late_variable());
            }
            if find(&self.scope().conditions, &name).is_some() {
                return Err(raise::duplicate_condition(&name));
            }
            self.scope().conditions.push((name, value));
            return Ok(());
        }
        if self.cursor.is_word(1, "CURSOR") {
            return self.cursor_declaration(block);
        }
        let mut names = vec![self.cursor.name()?];
        while self.cursor.take(&Token::Comma) {
            names.push(self.cursor.name()?);
        }
        let at = self.cursor.at;
        let mut types = Vec::with_capacity(names.len());
        for name in &names {
            self.cursor.at = at;
            types.push(self.declared_type(name)?);
        }
        let default = if self.cursor.take_word("DEFAULT") {
            Some(self.expression(at_semicolon)?)
        } else {
            None
        };
        if !block.cursors.is_empty() || !block.handlers.is_empty() {
            return Err(raise::late_variable());
        }
        for (name, local) in names.iter().zip(types) {
            let slot = self.declare(name, local, false)?;
            block.locals.push((slot, default.clone()));
        }
        Ok(())
    }

    fn cursor_declaration(&mut self, block: &mut Block) -> Result<(), DbError> {
        let name = self.cursor.name()?;
        self.cursor.at += 1;
        self.cursor.expect_word("FOR")?;
        if !block.handlers.is_empty() {
            return Err(raise::late_cursor());
        }
        if find(&self.scope().cursors, &name).is_some() {
            return Err(raise::duplicate_cursor(&name));
        }
        // The query sends nothing to the client, so even a function has it.
        let from = self.cursor.at;
        self.cursor.skip_until(at_semicolon);
        let text = self.text(from, self.cursor.at);
        let query = self.embedded(sql::statement(text, self.compiler.modes(), self)?, text)?;
        if !query.statement.class.query {
            return Err(raise::cursor_not_select());
        }
        let slot = self.cursors.len();
        self.cursors.push((name.clone(), query));
        self.scope().cursors.push((name, slot));
        block.cursors.push(slot);
        Ok(())
    }

    /// `SQLSTATE [VALUE] 'xxxxx'`, an error number or, for a handler, a
    /// condition name or class.
    fn condition_value(&mut self, handler: bool) -> Result<ConditionValue, DbError> {
        if self.cursor.take_word("SQLSTATE") {
            self.cursor.take_word("VALUE");
            let state = self.cursor.string()?;
            let valid = state.len() == 5
                && state
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte.is_ascii_uppercase())
                && !state.starts_with("00");
            return if valid {
                Ok(ConditionValue::State(state))
            } else {
                Err(raise::bad_sqlstate(&state))
            };
        }
        if let Some(Token::Number(digits, _)) = self.cursor.peek() {
            self.cursor.at += 1;
            return digits
                .parse::<u16>()
                .ok()
                .filter(|code| *code != 0)
                .map(ConditionValue::Code)
                .ok_or_else(|| raise::wrong_value("CONDITION", digits));
        }
        if !handler {
            return Err(self.cursor.error());
        }
        if self.cursor.take_word("SQLWARNING") {
            Ok(ConditionValue::Warning)
        } else if self.cursor.take_word("SQLEXCEPTION") {
            Ok(ConditionValue::Exception)
        } else if self.cursor.take_words(&["NOT", "FOUND"]) {
            Ok(ConditionValue::NotFound)
        } else {
            let name = self.cursor.name()?;
            self.condition(&name)
        }
    }

    fn handler(&mut self, exits: bool, block: &Block) -> Result<Handler, DbError> {
        self.cursor.expect_word("FOR")?;
        let mut conditions = Vec::new();
        loop {
            let condition = self.condition_value(true)?;
            if conditions.contains(&condition)
                || block
                    .handlers
                    .iter()
                    .any(|handler| handler.conditions.contains(&condition))
            {
                return Err(raise::duplicate_handler());
            }
            conditions.push(condition);
            if !self.cursor.take(&Token::Comma) {
                break;
            }
        }
        // A handler cannot jump to a label around its block.
        let labels = std::mem::take(&mut self.labels);
        let body = self.statement();
        self.labels = labels;
        Ok(Handler {
            exits,
            conditions,
            body: vec![body?],
        })
    }
}

/// Assignment, calls, conditions and dynamic SQL.
impl BodyParser<'_> {
    /// `SET` of variables. The forms that are not assignments, and a list that
    /// names nothing of the body, are statements of their own.
    fn set(&mut self) -> Result<Stmt, DbError> {
        let start = self.cursor.at;
        self.cursor.at += 1;
        let first = self.cursor.word_at(0).unwrap_or_default();
        let second = self.cursor.word_at(1).unwrap_or_default();
        let scoped = matches!(first.as_str(), "SESSION" | "GLOBAL" | "LOCAL");
        let other_statement = matches!(
            first.as_str(),
            "NAMES" | "CHARSET" | "TRANSACTION" | "ROLE" | "RESOURCE"
        ) || (first == "CHARACTER" && second == "SET")
            || (first == "DEFAULT" && second == "ROLE")
            || (scoped && second == "TRANSACTION")
            || (first == "PASSWORD"
                && (second == "FOR" || self.cursor.peek_at(1) == Some(&Token::Eq)));
        if other_statement {
            self.cursor.at = start;
            return self.sql_statement();
        }
        let mut assignments = Vec::new();
        let mut system = false;
        loop {
            let target = self.set_target()?;
            if let Target::System(name) = &target {
                self.compiler.validate_system_variable(name)?;
            }
            if !self.cursor.take(&Token::Eq) && !self.cursor.take(&Token::Assignment) {
                return Err(self.cursor.error());
            }
            system |= matches!(target, Target::System(_));
            let from = self.cursor.at;
            self.cursor.skip_until(at_list_end);
            if from == self.cursor.at {
                return Err(self.cursor.error());
            }
            assignments.push((target, from, self.cursor.at));
            if !self.cursor.take(&Token::Comma) {
                break;
            }
        }
        let end = self.cursor.at;
        // The statement parser knows the words, defaults and scopes of system
        // variables.
        if system && !self.names_used(start + 1, end) {
            return Ok(Stmt::Sql(Sql {
                statement: self.compiler.text(self.text(start, end))?,
                reads: Vec::new(),
            }));
        }
        assignments
            .into_iter()
            .map(|(target, from, to)| {
                let value = self.assigned(&target, from, to)?;
                Ok((target, value))
            })
            .collect::<Result<_, DbError>>()
            .map(Stmt::Set)
    }

    /// `SET sql_mode = ANSI`: a bare word given to a system variable is its own
    /// text.
    fn assigned(&self, target: &Target, from: usize, to: usize) -> Result<Expr, DbError> {
        if let ([only], Target::System(_)) = (&self.cursor.lexemes[from..to], target)
            && let Token::Word(word) = &only.token
            && self.slot(&word.value).is_none()
            && !word.value.starts_with('@')
        {
            return Ok(Expr::Literal(Value::Varchar(word.value.clone())));
        }
        self.expression_between(from, to)
    }

    fn names_used(&self, from: usize, to: usize) -> bool {
        self.cursor.lexemes[from..to].iter().any(|lexeme| {
            matches!(&lexeme.token, Token::Word(word)
                if self.slot(&word.value).is_some()
                    || (matches!(self.kind, Kind::Trigger { .. })
                        && (word.value.eq_ignore_ascii_case("NEW")
                            || word.value.eq_ignore_ascii_case("OLD"))))
        })
    }

    fn set_target(&mut self) -> Result<Target, DbError> {
        if let Some(name) = user_variable(&mut self.cursor) {
            return Ok(Target::User(name));
        }
        let Some(Token::Word(word)) = self.cursor.peek() else {
            return Err(self.cursor.error());
        };
        let first = &word.value;
        if self.cursor.peek_at(1) == Some(&Token::Period) {
            self.cursor.at += 2;
            let Some(Token::Word(column)) = self.cursor.peek() else {
                return Err(self.cursor.error());
            };
            self.cursor.at += 1;
            if let Kind::Trigger { before, .. } = self.kind
                && let Some(read) = self.row_column(first, &column.value)
            {
                return match read? {
                    Read::New(column) if before => Ok(Target::New(column)),
                    Read::New(_) => Err(raise::assign_old_or_after("NEW", "after ")),
                    _ => Err(raise::assign_old_or_after("OLD", "")),
                };
            }
            return Ok(Target::System(format!("{first}.{}", column.value)));
        }
        self.cursor.at += 1;
        if let Some(slot) = self.slot(first) {
            return Ok(Target::Local(slot));
        }
        if word.quote_style.is_none()
            && matches!(
                first.to_ascii_uppercase().as_str(),
                "SESSION" | "GLOBAL" | "LOCAL" | "PERSIST" | "PERSIST_ONLY"
            )
            && let Some(Token::Word(name)) = self.cursor.peek()
        {
            self.cursor.at += 1;
            return Ok(Target::System(format!("@@{first}.{}", name.value)));
        }
        Ok(Target::System(first.clone()))
    }

    fn call(&mut self) -> Result<Stmt, DbError> {
        self.cursor.expect_word("CALL")?;
        let name = self.cursor.qualified_name()?;
        let mut arguments = Vec::new();
        if self.cursor.take(&Token::LParen) && !self.cursor.take(&Token::RParen) {
            loop {
                let from = self.cursor.at;
                self.cursor
                    .skip_until(|cursor| cursor.peek() == Some(&Token::Comma));
                let to = self.cursor.at;
                arguments.push((
                    self.expression_between(from, to)?,
                    self.argument_target(from, to),
                ));
                if self.cursor.take(&Token::RParen) {
                    break;
                }
                self.cursor.expect(&Token::Comma)?;
            }
        }
        Ok(Stmt::Call(Call { name, arguments }))
    }

    /// The variable an argument is, if an `OUT` parameter may write to it.
    fn argument_target(&self, from: usize, to: usize) -> Option<Target> {
        let mut cursor = Cursor {
            at: from,
            lexemes: &self.cursor.lexemes[..to],
            text: self.cursor.text,
        };
        if let Some(name) = user_variable(&mut cursor) {
            return (cursor.at == to).then_some(Target::User(name));
        }
        match &self.cursor.lexemes[from..to] {
            [only] if sql::is_placeholder(&only.token) => Some(Target::Bind(
                self.cursor.lexemes[..from]
                    .iter()
                    .filter(|lexeme| sql::is_placeholder(&lexeme.token))
                    .count(),
            )),
            [only] => match self.read_of(&only.token)? {
                Read::Local(slot) => Some(Target::Local(slot)),
                _ => None,
            },
            [row, dot, column] if dot.token == Token::Period => {
                let (Token::Word(row), Token::Word(column)) = (&row.token, &column.token) else {
                    return None;
                };
                let Kind::Trigger {
                    before: true,
                    event,
                } = self.kind
                else {
                    return None;
                };
                match row_image(event, &row.value, &column.value)? {
                    Ok(Read::New(column)) => Some(Target::New(column)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn signal(&mut self, required: bool) -> Result<Signal, DbError> {
        let condition = if self.cursor.is_word(0, "SQLSTATE") {
            Some(self.condition_value(false)?)
        } else if matches!(self.cursor.peek(), Some(Token::Word(_)))
            && !self.cursor.is_word(0, "SET")
        {
            let name = self.cursor.name()?;
            let value = self.condition(&name)?;
            if !matches!(value, ConditionValue::State(_)) {
                return Err(raise::signal_bad_condition());
            }
            Some(value)
        } else if required {
            return Err(self.cursor.error());
        } else {
            None
        };
        let mut items: Vec<(&'static str, Expr)> = Vec::new();
        if self.cursor.take_word("SET") {
            loop {
                let Some(item) = self
                    .cursor
                    .word_at(0)
                    .and_then(|name| condition_item(&name))
                    .filter(|item| *item != "RETURNED_SQLSTATE")
                else {
                    return Err(self.cursor.error());
                };
                self.cursor.at += 1;
                if items.iter().any(|(known, _)| *known == item) {
                    return Err(raise::duplicate_signal_item(item));
                }
                self.cursor.expect(&Token::Eq)?;
                items.push((item, self.expression(at_list_end)?));
                if !self.cursor.take(&Token::Comma) {
                    break;
                }
            }
        }
        Ok(Signal { condition, items })
    }

    fn get_diagnostics(&mut self) -> Result<Stmt, DbError> {
        self.cursor.expect_word("GET")?;
        let stacked = self.cursor.take_word("STACKED");
        if !stacked {
            self.cursor.take_word("CURRENT");
        }
        self.cursor.expect_word("DIAGNOSTICS")?;
        let what = if self.cursor.take_word("CONDITION") {
            let from = self.cursor.at;
            if user_variable(&mut self.cursor).is_none() {
                self.cursor.at += 1;
            }
            let number = self.expression_between(from, self.cursor.at)?;
            let mut items = Vec::new();
            loop {
                let target = self.diagnostics_target()?;
                let Some(item) = self
                    .cursor
                    .word_at(0)
                    .and_then(|name| condition_item(&name))
                else {
                    return Err(self.cursor.error());
                };
                self.cursor.at += 1;
                items.push((target, item));
                if !self.cursor.take(&Token::Comma) {
                    break;
                }
            }
            Diagnostics::Condition { number, items }
        } else {
            let mut items = Vec::new();
            loop {
                let target = self.diagnostics_target()?;
                let item = if self.cursor.take_word("NUMBER") {
                    StatementItem::Number
                } else {
                    self.cursor.expect_word("ROW_COUNT")?;
                    StatementItem::RowCount
                };
                items.push((target, item));
                if !self.cursor.take(&Token::Comma) {
                    break;
                }
            }
            Diagnostics::Statement(items)
        };
        Ok(Stmt::GetDiagnostics { stacked, what })
    }

    fn diagnostics_target(&mut self) -> Result<Target, DbError> {
        let mut cursor = self.cursor.clone();
        let target = self.variable_target(&mut cursor)?;
        self.cursor.at = cursor.at;
        self.cursor.expect(&Token::Eq)?;
        Ok(target)
    }

    fn dynamic(&mut self, word: &str) -> Result<Stmt, DbError> {
        if self.kind.nested().is_some() {
            return Err(raise::dynamic_sql_not_allowed());
        }
        self.cursor.at += 1;
        match word {
            "PREPARE" => {
                let name = self.cursor.name()?;
                self.cursor.expect_word("FROM")?;
                let text = match user_variable(&mut self.cursor) {
                    Some(variable) => DynamicText::User(variable),
                    None => DynamicText::Literal(self.cursor.string()?),
                };
                Ok(Stmt::Prepare { name, text })
            }
            "EXECUTE" => {
                let name = self.cursor.name()?;
                let mut using = Vec::new();
                if self.cursor.take_word("USING") {
                    loop {
                        let Some(variable) = user_variable(&mut self.cursor) else {
                            return Err(self.cursor.error());
                        };
                        using.push(variable);
                        if !self.cursor.take(&Token::Comma) {
                            break;
                        }
                    }
                }
                Ok(Stmt::Execute { name, using })
            }
            _ => {
                self.cursor.expect_word("PREPARE")?;
                self.cursor.name().map(Stmt::Deallocate)
            }
        }
    }
}

/// `@name`, `` @`name` `` or `@'name'`, without the sign.
pub fn user_variable(cursor: &mut Cursor<'_>) -> Option<String> {
    let name = match cursor.peek()? {
        // The sign stands alone before a quoted name.
        Token::AtSign => "",
        Token::Word(word) if word.quote_style.is_none() => word.value.strip_prefix('@')?,
        _ => return None,
    };
    if name.starts_with('@') {
        return None;
    }
    if name.is_empty() {
        let quoted = match cursor.peek_at(1)? {
            Token::Word(word) if word.quote_style.is_some() => word.value.clone(),
            Token::SingleQuotedString(text) | Token::DoubleQuotedString(text) => text.clone(),
            _ => return None,
        };
        cursor.at += 2;
        return Some(quoted);
    }
    let mut name = name.to_string();
    cursor.at += 1;
    // A dot belongs to the name of a user variable.
    while cursor.peek() == Some(&Token::Period)
        && let Some(Token::Word(rest)) = cursor.peek_at(1)
    {
        name.push('.');
        name.push_str(&rest.value);
        cursor.at += 2;
    }
    Some(name)
}

/// The condition information item `name` is, in its own spelling.
fn condition_item(name: &str) -> Option<&'static str> {
    const ITEMS: [&str; 13] = [
        "CLASS_ORIGIN",
        "SUBCLASS_ORIGIN",
        "RETURNED_SQLSTATE",
        "MESSAGE_TEXT",
        "MYSQL_ERRNO",
        "CONSTRAINT_CATALOG",
        "CONSTRAINT_SCHEMA",
        "CONSTRAINT_NAME",
        "CATALOG_NAME",
        "SCHEMA_NAME",
        "TABLE_NAME",
        "COLUMN_NAME",
        "CURSOR_NAME",
    ];
    ITEMS
        .into_iter()
        .find(|item| item.eq_ignore_ascii_case(name))
}

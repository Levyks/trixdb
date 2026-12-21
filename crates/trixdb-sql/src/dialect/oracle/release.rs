//! What Oracle 11g Release 2 refuses of the language the current release
//! speaks.
//!
//! The grammar and the rewrites before it follow the current release, so a
//! clause 11g does not have is found here, in the written tokens, before they
//! run. One pass goes from left to right and stops at the first such clause,
//! as the server's own parser does: the number depends on the position. A name
//! that 11g has no function for is refused when it is bound, because a schema
//! may hold a function of that name. Every number was observed on 11.2.0.2.

use sqlparser::dialect::OracleDialect;
use sqlparser::tokenizer::{Token, Tokenizer};
use trixdb_core::{DbError, Release};

use crate::dialect::oracle::raise::refused;

/// Refuse `sql` where `release` does not have a clause it uses.
pub(crate) fn check(sql: &str, release: Release) -> Result<(), DbError> {
    // Neither release has the word, and each misses another one.
    let mut start = sql.split_ascii_whitespace();
    let recursive = start
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("WITH"))
        && start
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("RECURSIVE"))
        && !start
            .next()
            .is_none_or(|word| word.eq_ignore_ascii_case("AS") || word.starts_with('('));
    if recursive {
        return Err(match release {
            Release::Current => refused(2000, "missing AS keyword"),
            Release::Oracle11 => missing_keyword(),
        });
    }
    if release == Release::Current || crate::dialect::oracle::script::is_program_unit_ddl(sql) {
        return Ok(());
    }
    // Text that does not tokenize has the parser's error.
    let Ok(tokens) = Tokenizer::new(&OracleDialect {}, sql).tokenize() else {
        return Ok(());
    };
    let tokens: Vec<Token> = tokens
        .into_iter()
        .filter(|token| !matches!(token, Token::Whitespace(_) | Token::SemiColon | Token::EOF))
        .collect();
    let words = tokens
        .iter()
        .map(|token| match token {
            Token::Word(word) if word.quote_style.is_none() => word.value.to_ascii_uppercase(),
            _ => String::new(),
        })
        .collect();
    Scan {
        tokens,
        words,
        open: vec![Scope::default()],
    }
    .run()
}

/// The builtin functions Oracle gained after 11g.
pub(crate) fn is_newer_function(name: &str) -> bool {
    name.starts_with("JSON_")
        || name.starts_with("APPROX_")
        || matches!(
            name,
            "ANY_VALUE"
                | "BIT_AND_AGG"
                | "BIT_OR_AGG"
                | "BIT_XOR_AGG"
                | "CHECKSUM"
                | "COLLATION"
                | "CON_ID_TO_CON_NAME"
                | "JSON"
                | "KURTOSIS_POP"
                | "KURTOSIS_SAMP"
                | "SKEWNESS_POP"
                | "SKEWNESS_SAMP"
                | "STANDARD_HASH"
                | "TIME_BUCKET"
                | "TO_APPROX_COUNT_DISTINCT"
                | "TO_BOOLEAN"
                | "TO_VECTOR"
                | "VALIDATE_CONVERSION"
        )
}

/// One level of parentheses.
#[derive(Default)]
struct Scope {
    /// The word before the parenthesis.
    function: String,
    /// Whether the parentheses only group, inside a select list.
    groups_value: bool,
    /// A select list that has not reached its `FROM`.
    selecting: bool,
    /// Open `CASE` expressions, whose conditions may compare.
    cases: usize,
}

struct Scan {
    tokens: Vec<Token>,
    /// The unquoted words in upper case; empty for every other token.
    words: Vec<String>,
    open: Vec<Scope>,
}

fn missing_parenthesis() -> DbError {
    refused(907, "missing right parenthesis")
}

fn missing_from() -> DbError {
    refused(923, "FROM keyword not found where expected")
}

fn missing_keyword() -> DbError {
    refused(905, "missing keyword")
}

fn missing_expression() -> DbError {
    refused(936, "missing expression")
}

fn invalid_relation() -> DbError {
    refused(920, "invalid relational operator")
}

fn invalid_create() -> DbError {
    refused(901, "invalid CREATE command")
}

impl Scan {
    fn word(&self, at: usize) -> &str {
        self.words.get(at).map_or("", String::as_str)
    }

    /// The word `back` tokens before `at`.
    fn before(&self, at: usize, back: usize) -> &str {
        at.checked_sub(back).map_or("", |at| self.word(at))
    }

    fn previous(&self, at: usize) -> Option<&Token> {
        at.checked_sub(1).and_then(|at| self.tokens.get(at))
    }

    fn next_is(&self, at: usize, words: &[&str]) -> bool {
        words.contains(&self.word(at + 1))
    }

    /// Text after the end of a query: what is wrong is the missing end.
    fn ended(&self) -> DbError {
        if self.open.len() > 1 {
            missing_parenthesis()
        } else {
            refused(933, "SQL command not properly ended")
        }
    }

    /// Whether a condition is expected at `at`.
    fn is_condition(&self, at: usize) -> bool {
        let mut at = at;
        while let Some(Token::LParen) = self.previous(at) {
            at -= 1;
        }
        matches!(
            self.before(at, 1),
            "WHERE" | "AND" | "OR" | "NOT" | "WHEN" | "ON" | "HAVING"
        )
    }

    fn run(mut self) -> Result<(), DbError> {
        self.statement()?;
        let table =
            matches!(self.word(0), "CREATE" | "ALTER") && (1..4).any(|at| self.word(at) == "TABLE");
        let mut defines_columns = table;
        for at in 0..self.tokens.len() {
            if let Token::Word(word) = &self.tokens[at]
                && word.value.len() > 30
            {
                return Err(refused(972, "identifier is too long"));
            }
            defines_columns &= self.word(at) != "SELECT";
            if defines_columns {
                self.column(at)?;
            }
            match &self.tokens[at] {
                Token::LParen => {
                    let groups_value = (self.before(at, 1) == "SELECT"
                        || !matches!(self.previous(at), Some(Token::Word(_))))
                        && self
                            .open
                            .last()
                            .is_some_and(|scope| scope.selecting && scope.cases == 0);
                    let function = self.before(at, 1).to_string();
                    self.open.push(Scope {
                        function,
                        groups_value,
                        ..Scope::default()
                    });
                }
                Token::RParen => self.close(at)?,
                Token::Comma
                    if self.open.len() == 1
                        && self.word(0) == "INSERT"
                        && matches!(self.previous(at), Some(Token::RParen))
                        && self.words[..at].iter().any(|word| word == "VALUES") =>
                {
                    return Err(self.ended());
                }
                Token::Eq | Token::Neq | Token::Lt | Token::Gt | Token::LtEq | Token::GtEq => {
                    self.comparison()?;
                }
                Token::Mul
                    if self.open.last().is_some_and(|scope| {
                        scope.function == "JSON_OBJECT" || scope.function == "APPROX_COUNT"
                    }) && matches!(self.previous(at), Some(Token::LParen)) =>
                {
                    return Err(missing_expression());
                }
                Token::Word(_) if !self.words[at].is_empty() => self.keyword(at)?,
                _ => {}
            }
        }
        match self.open.iter().any(|scope| scope.selecting) {
            true => Err(missing_from()),
            false => Ok(()),
        }
    }

    /// Conditions are no values: a select list holds none outside `CASE`.
    fn comparison(&self) -> Result<(), DbError> {
        match self.open.last() {
            Some(scope) if scope.cases > 0 => Ok(()),
            Some(scope) if scope.selecting => Err(missing_from()),
            Some(scope) if scope.groups_value => Err(missing_parenthesis()),
            _ => Ok(()),
        }
    }

    fn close(&mut self, at: usize) -> Result<(), DbError> {
        let Some(scope) = self.open.pop() else {
            return Ok(());
        };
        if self.open.is_empty() {
            self.open.push(Scope::default());
        }
        if scope.selecting {
            return Err(missing_from());
        }
        match scope.function.as_str() {
            "LISTAGG" if !self.next_is(at, &["WITHIN"]) => {
                Err(refused(2000, "missing WITHIN keyword"))
            }
            "JSON_EXISTS" => {
                // The name of the function stands before its parenthesis.
                let mut depth = 0;
                let name = (0..at).rev().find(|&at| {
                    match self.tokens[at] {
                        Token::RParen => depth += 1,
                        Token::LParen if depth == 0 => return true,
                        Token::LParen => depth -= 1,
                        _ => {}
                    }
                    false
                });
                match name.and_then(|paren| paren.checked_sub(1)) {
                    Some(name) if self.is_condition(name) => Err(invalid_relation()),
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    /// What the first words of the statement decide.
    fn statement(&self) -> Result<(), DbError> {
        let word = |at| self.word(at);
        match word(0) {
            "WITH" if matches!(word(1), "FUNCTION" | "PROCEDURE") => Err(missing_keyword()),
            "CREATE" => {
                let mut at = 1;
                if word(1) == "OR" && word(2) == "REPLACE" {
                    at = 3;
                }
                while matches!(
                    word(at),
                    "GLOBAL"
                        | "TEMPORARY"
                        | "UNIQUE"
                        | "BITMAP"
                        | "PUBLIC"
                        | "FORCE"
                        | "MATERIALIZED"
                ) {
                    at += 1;
                }
                match word(at) {
                    "PRIVATE" => return Err(missing_keyword()),
                    "DOMAIN" | "BLOCKCHAIN" | "IMMUTABLE" => return Err(invalid_create()),
                    _ => {}
                }
                if word(at + 1) != "IF" || word(at + 2) != "NOT" {
                    return Ok(());
                }
                Err(match word(at) {
                    "VIEW" | "SYNONYM" => missing_keyword(),
                    "SEQUENCE" => refused(933, "SQL command not properly ended"),
                    "INDEX" => refused(969, "missing ON keyword"),
                    _ => refused(922, "missing or invalid option"),
                })
            }
            "DROP" if (1..4).any(|at| word(at) == "IF" && word(at + 1) == "EXISTS") => {
                Err(refused(933, "SQL command not properly ended"))
            }
            "ALTER" if word(1) == "TABLE" && word(2) == "IF" && word(3) == "EXISTS" => {
                Err(refused(1735, "invalid ALTER TABLE option"))
            }
            _ => Ok(()),
        }
    }

    /// The clauses of a column definition.
    fn column(&self, at: usize) -> Result<(), DbError> {
        let altering = self.word(0) == "ALTER";
        let inside = self.open.len() > 1 || altering;
        match self.word(at) {
            "IDENTITY" if self.before(at, 1) == "AS" => Err(refused(2000, "missing ( keyword")),
            "GENERATED" if self.next_is(at, &["BY"]) => {
                Err(refused(2000, "missing ALWAYS keyword"))
            }
            "DEFAULT" if self.next_is(at, &["ON"]) && self.word(at + 2) == "NULL" => {
                Err(missing_expression())
            }
            "INVISIBLE" | "VISIBLE" if inside && at > 2 => {
                if self.words.iter().take(at).any(|word| word == "MODIFY") {
                    Err(refused(22858, "invalid alteration of datatype"))
                } else if self.words.iter().take(at).any(|word| word == "INDEX") {
                    Ok(())
                } else {
                    Err(missing_parenthesis())
                }
            }
            "ANNOTATIONS" | "COLLATE" if inside => Err(missing_parenthesis()),
            "NEXTVAL" | "CURRVAL" if matches!(self.previous(at), Some(Token::Period)) => {
                Err(refused(984, "column not allowed here"))
            }
            "BOOLEAN" | "BOOL" | "JSON" | "VECTOR" if inside => {
                let named = matches!(self.previous(at), Some(Token::Word(_)))
                    && (matches!(
                        at.checked_sub(2).and_then(|at| self.tokens.get(at)),
                        Some(Token::LParen | Token::Comma)
                    ) || matches!(self.before(at, 2), "ADD" | "MODIFY"));
                match named {
                    true => Err(refused(902, "invalid datatype")),
                    false => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    fn keyword(&mut self, at: usize) -> Result<(), DbError> {
        let word = self.words[at].clone();
        if matches!(self.previous(at), Some(Token::Period)) {
            return Ok(());
        }
        let function = self
            .open
            .last()
            .map_or(String::new(), |scope| scope.function.clone());
        let argument = matches!(self.previous(at), Some(Token::LParen | Token::Comma));
        if function.starts_with("JSON_") {
            self.json_clause(at, &function, argument)?;
        }
        let next = self.word(at + 1).to_string();
        let next = next.as_str();
        match word.as_str() {
            "SELECT" => {
                if let Some(scope) = self.open.last_mut() {
                    scope.selecting = true;
                    scope.cases = 0;
                    // Parentheses that open a scalar subquery hold a query,
                    // not a grouped value: its WHERE may compare.
                    scope.groups_value = false;
                }
                Ok(())
            }
            "FROM" => {
                // NTH_VALUE(...) FROM FIRST belongs to the list.
                if matches!(next, "FIRST" | "LAST")
                    && matches!(self.word(at + 2), "OVER" | "IGNORE" | "RESPECT")
                {
                    return Ok(());
                }
                let values = matches!(self.tokens.get(at + 1), Some(Token::LParen))
                    && self.word(at + 2) == "VALUES";
                let outer = self.open.len() == 1;
                let selects = self.words[..at].iter().any(|word| word == "SELECT");
                if let Some(scope) = self.open.last_mut() {
                    scope.selecting = false;
                }
                if values {
                    return Err(refused(903, "invalid table name"));
                }
                let first = self.word(0);
                if outer && !selects && (first == "UPDATE" || first == "DELETE" && at > 1) {
                    return Err(self.ended());
                }
                if next == "JSON_TABLE" {
                    return Err(self.ended());
                }
                Ok(())
            }
            "WHERE" | "GROUP" | "ORDER" | "HAVING" | "UNION" | "INTERSECT" | "MINUS"
                if self.open.last().is_some_and(|scope| scope.selecting)
                    && self.before(at, 1) != "WITHIN" =>
            {
                Err(missing_from())
            }
            "INTERSECT" | "MINUS" if next == "ALL" => Err(refused(928, "missing SELECT keyword")),
            "EXCEPT"
                if matches!(next, "SELECT" | "ALL")
                    || matches!(self.tokens.get(at + 1), Some(Token::LParen)) =>
            {
                if let Some(scope) = self.open.last_mut() {
                    scope.selecting = false;
                }
                Err(self.ended())
            }
            "CASE" => {
                if let Some(scope) = self.open.last_mut() {
                    scope.cases += 1;
                }
                Ok(())
            }
            "END" => {
                if let Some(scope) = self.open.last_mut() {
                    scope.cases = scope.cases.saturating_sub(1);
                }
                Ok(())
            }
            "LIKE" | "BETWEEN" => self.comparison(),
            // A row limit: FETCH FIRST [n [PERCENT]] ROWS.
            "FETCH" if matches!(next, "FIRST" | "NEXT") && self.limits_rows(at + 2) => {
                Err(self.ended())
            }
            "LIMIT"
                if matches!(self.tokens.get(at + 1), Some(Token::Number(..)))
                    && !argument
                    && self.before(at, 1) != "SELECT" =>
            {
                Err(self.ended())
            }
            "OFFSET" if self.limits_rows(at + 1) => Err(self.ended()),
            "LATERAL" if matches!(self.tokens.get(at + 1), Some(Token::LParen)) => {
                let joined = self.before(at, 1) == "JOIN" && self.before(at, 2) != "CROSS";
                Err(if joined {
                    missing_keyword()
                } else {
                    self.ended()
                })
            }
            "CROSS" if next == "APPLY" => Err(missing_keyword()),
            "OUTER" if next == "APPLY" => Err(self.ended()),
            "MATCH_RECOGNIZE" | "QUALIFY" if !argument => Err(self.ended()),
            "OVER" if !matches!(self.tokens.get(at + 1), Some(Token::LParen)) => {
                match self.previous(at) {
                    Some(Token::RParen) => Err(missing_from()),
                    _ => Ok(()),
                }
            }
            "FILTER"
                if matches!(self.previous(at), Some(Token::RParen))
                    && matches!(self.tokens.get(at + 1), Some(Token::LParen)) =>
            {
                Err(missing_from())
            }
            "GROUPS"
                if function == "OVER"
                    && (matches!(next, "BETWEEN" | "UNBOUNDED" | "CURRENT")
                        || matches!(self.tokens.get(at + 1), Some(Token::Number(..)))) =>
            {
                Err(missing_parenthesis())
            }
            "EXCLUDE"
                if function == "OVER" && matches!(next, "CURRENT" | "TIES" | "GROUP" | "NO") =>
            {
                Err(missing_parenthesis())
            }
            "BY" if self.before(at, 1) == "GROUP" && next == "ALL" => Err(missing_expression()),
            "BY" if self.word(0) == "INSERT" && self.open.len() == 1 && next == "NAME" => {
                Err(refused(926, "missing VALUES keyword"))
            }
            "USING" if self.word(0) == "DELETE" && self.open.len() == 1 => Err(self.ended()),
            "IS" => {
                let negated = next == "NOT";
                match self.word(at + 1 + usize::from(negated)) {
                    "JSON" => Err(refused(908, "missing NULL keyword")),
                    "TRUE" | "FALSE" | "UNKNOWN" => Err(self.ended()),
                    _ => Ok(()),
                }
            }
            "TRUE" | "FALSE" if self.is_condition(at) && !self.compared(at + 1) => {
                Err(invalid_relation())
            }
            "ON" if next == "CONVERSION" && self.word(at + 2) == "ERROR" => {
                Err(missing_parenthesis())
            }
            "AS" if function == "VALIDATE_CONVERSION" => Err(missing_parenthesis()),
            "AS" if function == "CAST" && matches!(next, "BOOLEAN" | "JSON" | "VECTOR") => {
                Err(refused(902, "invalid datatype"))
            }
            "DISTINCT" if function == "LISTAGG" => Err(refused(
                30482,
                "DISTINCT option not allowed for this function",
            )),
            "ON" if function == "LISTAGG" && next == "OVERFLOW" => Err(missing_parenthesis()),
            "CASCADE" if self.word(0) == "TRUNCATE" => Err(refused(
                3291,
                "Invalid truncate option - missing STORAGE keyword",
            )),
            "SESSION" | "SCALE" | "NOSCALE" | "KEEP" | "NOKEEP" | "SHARD"
                if matches!(self.word(0), "CREATE" | "ALTER")
                    && self.word(1) == "SEQUENCE"
                    && at > 2 =>
            {
                Err(self.ended())
            }
            _ => Ok(()),
        }
    }

    /// Whether the tokens from `at` read as a row count and `ROW` or `ROWS`.
    fn limits_rows(&self, at: usize) -> bool {
        let mut depth = 0usize;
        for at in at..self.tokens.len() {
            match &self.tokens[at] {
                Token::LParen => depth += 1,
                Token::RParen if depth == 0 => return false,
                Token::RParen => depth -= 1,
                Token::Comma if depth == 0 => return false,
                _ => match self.word(at) {
                    "ROW" | "ROWS" if depth == 0 => return true,
                    "FROM" | "SELECT" | "WHERE" if depth == 0 => return false,
                    _ => {}
                },
            }
        }
        false
    }

    /// Whether an operator follows, which makes the word a compared name.
    fn compared(&self, at: usize) -> bool {
        matches!(
            self.tokens.get(at),
            Some(Token::Eq | Token::Neq | Token::Lt | Token::Gt | Token::LtEq | Token::GtEq)
        ) || matches!(self.word(at), "IS" | "IN" | "LIKE" | "BETWEEN" | "NOT")
    }

    /// Words inside the parentheses of an SQL/JSON function that are no
    /// arguments.
    fn json_clause(&self, at: usize, function: &str, argument: bool) -> Result<(), DbError> {
        let followed = !matches!(
            self.tokens.get(at + 1),
            None | Some(Token::Comma | Token::RParen | Token::Period)
        );
        match self.word(at) {
            "SET" | "REMOVE" | "INSERT" | "REPLACE" | "APPEND" | "RENAME" | "KEEP"
                if function == "JSON_TRANSFORM" && argument && followed =>
            {
                Err(refused(
                    1747,
                    "invalid user.table.column, table.column, or column specification",
                ))
            }
            "KEY" if argument && followed => Err(missing_parenthesis()),
            "RETURNING" | "DEFAULT" | "ERROR" | "NULL" | "WITH" | "WITHOUT" | "TRUE" | "FALSE"
            | "VALUE" | "ABSENT" | "EMPTY" | "FORMAT" | "COLUMNS" | "PASSING" | "PRETTY"
            | "ASCII" | "STRICT"
                if !argument =>
            {
                Err(missing_parenthesis())
            }
            _ => Ok(()),
        }
    }
}

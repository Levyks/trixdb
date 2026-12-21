//! The `sqlparser` dialect of a MySQL session: what its SQL mode changes about
//! reading text, MySQL's operator precedence, and the calls whose arguments are
//! not a plain list.
//!
//! Forms the syntax tree has no node for become calls of functions whose names
//! start with [`FORM`], which no client text can spell.

use std::any::TypeId;

use sqlparser::ast::{
    BinaryOperator, CastKind, DataType, DateTimeField, Expr, Function, FunctionArg,
    FunctionArgExpr, FunctionArgumentList, FunctionArguments, Ident, Interval, ObjectName,
    Statement, UnaryOperator, Value,
};
use sqlparser::dialect::{Dialect, MySqlDialect};
use sqlparser::keywords::Keyword;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::Token;
use trixdb_ir::mysql::SqlModes;

/// Marks a call that stands for a form with its own syntax.
pub const FORM: &str = "\u{1}";

const BASE: MySqlDialect = MySqlDialect {};

/// The grammar under one set of lexical modes.
#[derive(Debug, Clone, Copy)]
pub struct MySql {
    pub modes: SqlModes,
}

mod precedence {
    pub const ASSIGN: u8 = 1;
    pub const OR: u8 = 5;
    pub const XOR: u8 = 7;
    pub const AND: u8 = 10;
    pub const NOT: u8 = 15;
    pub const COMPARE: u8 = 20;
    pub const BIT_OR: u8 = 22;
    pub const BIT_AND: u8 = 23;
    pub const SHIFT: u8 = 25;
    pub const ADD: u8 = 30;
    pub const MULTIPLY: u8 = 40;
    pub const BIT_XOR: u8 = 42;
    pub const CONCAT: u8 = 43;
    pub const UNARY: u8 = 44;
    pub const COLLATE: u8 = 46;
    pub const ARROW: u8 = 60;
}

/// The grammar for `modes`, of which only the lexical ones matter.
pub fn grammar(modes: SqlModes) -> &'static MySql {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static KNOWN: OnceLock<Mutex<HashMap<u64, &'static MySql>>> = OnceLock::new();
    let modes = modes.lexical();
    let mut known = KNOWN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // One for each combination of the lexical modes, so never freed.
    known
        .entry(modes.0)
        .or_insert_with(|| Box::leak(Box::new(MySql { modes })))
}

/// A form named `name` over `args`.
pub fn form(name: &str, args: Vec<Expr>) -> Expr {
    Expr::Function(Function {
        name: ObjectName::from(vec![Ident::new(format!("{FORM}{name}"))]),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args: args
                .into_iter()
                .map(|arg| FunctionArg::Unnamed(FunctionArgExpr::Expr(arg)))
                .collect(),
            clauses: Vec::new(),
        }),
        filter: None,
        null_treatment: None,
        over: None,
        within_group: Vec::new(),
    })
}

fn text(value: impl Into<String>) -> Expr {
    Expr::value(Value::SingleQuotedString(value.into()))
}

fn word(parser: &mut Parser) -> Result<String, ParserError> {
    match parser.next_token().token {
        Token::Word(word) => Ok(word.value.to_ascii_uppercase()),
        other => Err(ParserError::ParserError(format!(
            "Expected: a word, found: {other}"
        ))),
    }
}

fn peek_word(parser: &Parser) -> Option<String> {
    match &parser.peek_token_ref().token {
        Token::Word(word) if word.quote_style.is_none() => Some(word.value.to_ascii_uppercase()),
        _ => None,
    }
}

fn eat_word(parser: &mut Parser, wanted: &str) -> bool {
    if peek_word(parser).as_deref() == Some(wanted) {
        parser.next_token();
        return true;
    }
    false
}

fn is_unit(name: &str) -> bool {
    trixdb_ir::mysql::temporal::Unit::parse(name).is_some()
}

/// `INTERVAL expr unit`, after the keyword. The function `INTERVAL(a, b, ...)`
/// is told from it by what follows the closing parenthesis.
fn interval(parser: &mut Parser) -> Result<Expr, ParserError> {
    let function = parser.maybe_parse(|parser| {
        parser.expect_token(&Token::LParen)?;
        let args = parser.parse_comma_separated(Parser::parse_expr)?;
        parser.expect_token(&Token::RParen)?;
        if args.len() < 2 {
            return Err(ParserError::ParserError("not the function".into()));
        }
        Ok(args)
    })?;
    if let Some(args) = function {
        return Ok(form("INTERVAL", args));
    }
    let value = parser.parse_expr()?;
    let unit = word(parser)?;
    if !is_unit(&unit) {
        return Err(ParserError::ParserError(format!(
            "Expected: an interval unit, found: {unit}"
        )));
    }
    Ok(Expr::Interval(Interval {
        value: Box::new(value),
        leading_field: Some(DateTimeField::Custom(Ident::new(unit))),
        leading_precision: None,
        last_field: None,
        fractional_seconds_precision: None,
    }))
}

/// The type of `CAST(... AS type)` in forms `sqlparser` does not read.
fn cast_type(parser: &mut Parser) -> Result<DataType, ParserError> {
    let custom = |name: &str, modifiers: Vec<String>| {
        DataType::Custom(ObjectName::from(vec![Ident::new(name)]), modifiers)
    };
    let name = peek_word(parser).unwrap_or_default();
    let length = |parser: &mut Parser| -> Result<Vec<String>, ParserError> {
        if !parser.consume_token(&Token::LParen) {
            return Ok(Vec::new());
        }
        let len = parser.parse_literal_uint()?;
        parser.expect_token(&Token::RParen)?;
        Ok(vec![len.to_string()])
    };
    Ok(match name.as_str() {
        "CHAR" | "CHARACTER" | "NCHAR" => {
            parser.next_token();
            let mut modifiers = length(parser)?;
            if modifiers.is_empty() {
                modifiers.push(String::new());
            }
            let charset = if name == "NCHAR" {
                Some("utf8mb3".to_string())
            } else if parser.parse_keyword(Keyword::CHARSET)
                || parser.parse_keywords(&[Keyword::CHARACTER, Keyword::SET])
            {
                Some(word(parser)?.to_lowercase())
            } else if eat_word(parser, "ASCII") {
                Some("latin1".to_string())
            } else if eat_word(parser, "UNICODE") {
                Some("ucs2".to_string())
            } else {
                None
            };
            modifiers.extend(charset);
            custom("CHAR", modifiers)
        }
        "BINARY" => {
            parser.next_token();
            custom("BINARY", length(parser)?)
        }
        "SIGNED" | "UNSIGNED" => {
            parser.next_token();
            let _ = eat_word(parser, "INTEGER") || eat_word(parser, "INT");
            custom(&name, Vec::new())
        }
        "YEAR" | "POINT" | "LINESTRING" | "POLYGON" | "MULTIPOINT" | "MULTILINESTRING"
        | "MULTIPOLYGON" | "GEOMETRYCOLLECTION" => {
            parser.next_token();
            custom(&name, Vec::new())
        }
        _ => parser.parse_data_type()?,
    })
}

fn cast(expr: Expr, data_type: DataType) -> Expr {
    Expr::Cast {
        kind: CastKind::Cast,
        expr: Box::new(expr),
        data_type,
        array: false,
        format: None,
    }
}

/// A call whose arguments are not a list of expressions. The parser stands
/// behind the opening parenthesis.
fn special_call(name: &str, parser: &mut Parser) -> Result<Option<Expr>, ParserError> {
    let close = |parser: &mut Parser| parser.expect_token(&Token::RParen).map(|_| ());
    Ok(Some(match name {
        "CAST" => {
            let expr = parser.parse_expr()?;
            if eat_word(parser, "AT") {
                parser.expect_keyword_is(Keyword::TIME)?;
                parser.expect_keyword_is(Keyword::ZONE)?;
                let _ = eat_word(parser, "INTERVAL");
                let zone = parser.parse_expr()?;
                parser.expect_keyword_is(Keyword::AS)?;
                let data_type = cast_type(parser)?;
                close(parser)?;
                return Ok(Some(cast(
                    form("AT_TIME_ZONE", vec![expr, zone]),
                    data_type,
                )));
            }
            parser.expect_keyword_is(Keyword::AS)?;
            let data_type = cast_type(parser)?;
            let array = eat_word(parser, "ARRAY");
            close(parser)?;
            if array {
                form("CAST_ARRAY", vec![cast(expr, data_type)])
            } else {
                cast(expr, data_type)
            }
        }
        "CONVERT" => {
            let expr = parser.parse_expr()?;
            if parser.parse_keyword(Keyword::USING) {
                let charset = match parser.next_token().token {
                    Token::Word(word) => word.value,
                    Token::SingleQuotedString(name) => name,
                    other => {
                        return Err(ParserError::ParserError(format!(
                            "Expected: a character set, found: {other}"
                        )));
                    }
                };
                close(parser)?;
                form("CONVERT_USING", vec![expr, text(charset)])
            } else {
                parser.expect_token(&Token::Comma)?;
                let data_type = cast_type(parser)?;
                close(parser)?;
                cast(expr, data_type)
            }
        }
        "CHAR" => {
            let args = parser.parse_comma_separated(Parser::parse_expr)?;
            let mut all = vec![text("")];
            if parser.parse_keyword(Keyword::USING) {
                all[0] = text(word(parser)?.to_lowercase());
            }
            close(parser)?;
            all.extend(args);
            form("CHAR", all)
        }
        "WEIGHT_STRING" => {
            let expr = parser.parse_expr()?;
            let mut args = vec![expr];
            if parser.parse_keyword(Keyword::AS) {
                let kind = word(parser)?;
                parser.expect_token(&Token::LParen)?;
                let len = parser.parse_literal_uint()?;
                parser.expect_token(&Token::RParen)?;
                args.push(Expr::value(Value::Number(len.to_string(), false)));
                args.push(text(kind));
            }
            close(parser)?;
            form("WEIGHT_STRING", args)
        }
        "GET_FORMAT" => {
            let kind = word(parser)?;
            parser.expect_token(&Token::Comma)?;
            let style = parser.parse_expr()?;
            close(parser)?;
            form("GET_FORMAT", vec![text(kind), style])
        }
        "TIMESTAMPADD" | "TIMESTAMPDIFF" => {
            let unit = word(parser)?;
            let unit = unit.strip_prefix("SQL_TSI_").unwrap_or(&unit).to_string();
            if !is_unit(&unit) || unit.contains('_') && unit != "FRAC_SECOND" {
                return Err(ParserError::ParserError(format!(
                    "Expected: a time unit, found: {unit}"
                )));
            }
            parser.expect_token(&Token::Comma)?;
            let first = parser.parse_expr()?;
            parser.expect_token(&Token::Comma)?;
            let second = parser.parse_expr()?;
            close(parser)?;
            form(name, vec![text(unit), first, second])
        }
        "EXTRACT" => {
            let unit = word(parser)?;
            if !is_unit(&unit) {
                return Err(ParserError::ParserError(format!(
                    "Expected: a time unit, found: {unit}"
                )));
            }
            parser.expect_keyword_is(Keyword::FROM)?;
            let expr = parser.parse_expr()?;
            close(parser)?;
            form("EXTRACT", vec![text(unit), expr])
        }
        "JSON_VALUE" => {
            let document = parser.parse_expr()?;
            parser.expect_token(&Token::Comma)?;
            let path = parser.parse_expr()?;
            let mut returning = None;
            if parser.parse_keyword(Keyword::RETURNING) {
                returning = Some(cast_type(parser)?);
            }
            let null = || Expr::value(Value::Null);
            let (mut flags, mut empty, mut failed) = (0, null(), null());
            // `<response> ON EMPTY`, then `<response> ON ERROR`.
            for _ in 0..2 {
                let (kind, value) = if parser.parse_keyword(Keyword::NULL) {
                    (0, null())
                } else if eat_word(parser, "ERROR") {
                    (1, null())
                } else if parser.parse_keyword(Keyword::DEFAULT) {
                    (2, parser.parse_expr()?)
                } else {
                    break;
                };
                parser.expect_keyword_is(Keyword::ON)?;
                if eat_word(parser, "EMPTY") {
                    (flags, empty) = (flags | kind, value);
                } else {
                    parser.expect_keyword_is(Keyword::ERROR)?;
                    (flags, failed) = (flags | kind << 2, value);
                }
            }
            close(parser)?;
            let flags = Expr::value(Value::Number(flags.to_string(), false));
            let call = form("JSON_VALUE", vec![document, path, flags, empty, failed]);
            match returning {
                Some(data_type) => cast(call, data_type),
                None => call,
            }
        }
        "MATCH" => {
            // Only `MATCH (columns) AGAINST (...)` reaches here.
            let columns = parser.parse_comma_separated(Parser::parse_expr)?;
            close(parser)?;
            return against(columns, parser).map(Some);
        }
        _ => return Ok(None),
    }))
}

fn against(columns: Vec<Expr>, parser: &mut Parser) -> Result<Expr, ParserError> {
    parser.expect_keyword_is(Keyword::AGAINST)?;
    parser.expect_token(&Token::LParen)?;
    let query = parser.parse_subexpr(precedence::COMPARE + 1)?;
    let mut mode = "NATURAL";
    if parser.parse_keyword(Keyword::IN) {
        if parser.parse_keyword(Keyword::BOOLEAN) {
            mode = "BOOLEAN";
        } else {
            parser.expect_keyword_is(Keyword::NATURAL)?;
            parser.expect_keyword_is(Keyword::LANGUAGE)?;
        }
        parser.expect_keyword_is(Keyword::MODE)?;
    }
    if mode == "NATURAL" && parser.parse_keyword(Keyword::WITH) {
        parser.expect_keyword_is(Keyword::QUERY)?;
        parser.expect_keyword_is(Keyword::EXPANSION)?;
        mode = "EXPANSION";
    }
    parser.expect_token(&Token::RParen)?;
    let mut args = vec![text(mode), query];
    args.extend(columns);
    Ok(form("MATCH", args))
}

impl MySql {
    fn prefix(&self, parser: &mut Parser) -> Result<Option<Expr>, ParserError> {
        let (first, second) = {
            let [a, b] = parser.peek_tokens_ref::<2>();
            (a.token.clone(), b.token.clone())
        };
        match &first {
            Token::Word(word) if word.quote_style.is_none() => {
                let name = word.value.to_ascii_uppercase();
                if second == Token::LParen {
                    let call = matches!(
                        name.as_str(),
                        "CAST"
                            | "CONVERT"
                            | "CHAR"
                            | "WEIGHT_STRING"
                            | "GET_FORMAT"
                            | "TIMESTAMPADD"
                            | "TIMESTAMPDIFF"
                            | "EXTRACT"
                            | "JSON_VALUE"
                            | "MATCH"
                    );
                    if call {
                        parser.next_token();
                        parser.next_token();
                        return special_call(&name, parser);
                    }
                }
                match name.as_str() {
                    "INTERVAL" => {
                        parser.next_token();
                        interval(parser).map(Some)
                    }
                    "NOT" if self.modes.has(SqlModes::HIGH_NOT_PRECEDENCE) => {
                        parser.next_token();
                        let expr = parser.parse_subexpr(precedence::UNARY)?;
                        Ok(Some(not(expr)))
                    }
                    "BINARY" if second != Token::LParen || true => {
                        // `BINARY x` is an operator; `BINARY` is no column.
                        if matches!(
                            second,
                            Token::Comma | Token::RParen | Token::EOF | Token::SemiColon
                        ) {
                            return Ok(None);
                        }
                        parser.next_token();
                        let expr = parser.parse_subexpr(precedence::COLLATE)?;
                        Ok(Some(cast(
                            expr,
                            DataType::Custom(
                                ObjectName::from(vec![Ident::new("BINARY")]),
                                Vec::new(),
                            ),
                        )))
                    }
                    "ROW" if second == Token::LParen => {
                        parser.next_token();
                        parser.next_token();
                        let items = parser.parse_comma_separated(Parser::parse_expr)?;
                        parser.expect_token(&Token::RParen)?;
                        Ok(Some(Expr::Tuple(items)))
                    }
                    "MATCH" => {
                        parser.next_token();
                        let mut columns = vec![parser.parse_subexpr(precedence::UNARY)?];
                        while parser.consume_token(&Token::Comma) {
                            columns.push(parser.parse_subexpr(precedence::UNARY)?);
                        }
                        against(columns, parser).map(Some)
                    }
                    // An introducer before a literal in any of its forms.
                    _ if name.starts_with('_')
                        && trixdb_core::CharsetId::from_name(&name[1..]).is_some()
                        && is_literal(&second) =>
                    {
                        let charset = name[1..].to_lowercase();
                        parser.next_token();
                        let value = parser.parse_value()?;
                        Ok(Some(form(
                            "INTRODUCED",
                            vec![text(charset), Expr::Value(value)],
                        )))
                    }
                    _ => Ok(None),
                }
            }
            Token::ExclamationMark => {
                parser.next_token();
                let expr = parser.parse_subexpr(precedence::UNARY)?;
                Ok(Some(not(expr)))
            }
            Token::Tilde => {
                parser.next_token();
                let expr = parser.parse_subexpr(precedence::UNARY)?;
                Ok(Some(Expr::UnaryOp {
                    op: UnaryOperator::BitwiseNot,
                    expr: Box::new(expr),
                }))
            }
            Token::Minus | Token::Plus => {
                let op = if first == Token::Minus {
                    UnaryOperator::Minus
                } else {
                    UnaryOperator::Plus
                };
                parser.next_token();
                let expr = parser.parse_subexpr(precedence::UNARY)?;
                Ok(Some(Expr::UnaryOp {
                    op,
                    expr: Box::new(expr),
                }))
            }
            // ODBC: {d '...'}, {t '...'}, {ts '...'} and {fn call}.
            Token::LBrace => {
                let Token::Word(kind) = &second else {
                    return Ok(None);
                };
                let data_type = match kind.value.to_ascii_lowercase().as_str() {
                    "d" => "DATE",
                    "t" => "TIME",
                    "ts" => "TIMESTAMP",
                    _ => return Ok(None),
                };
                parser.next_token();
                parser.next_token();
                let value = parser.parse_value()?;
                parser.expect_token(&Token::RBrace)?;
                Ok(Some(form(data_type, vec![Expr::Value(value)])))
            }
            _ => Ok(None),
        }
    }
}

fn not(expr: Expr) -> Expr {
    Expr::UnaryOp {
        op: UnaryOperator::Not,
        expr: Box::new(expr),
    }
}

fn is_literal(token: &Token) -> bool {
    matches!(
        token,
        Token::SingleQuotedString(_)
            | Token::DoubleQuotedString(_)
            | Token::HexStringLiteral(_)
            | Token::SingleQuotedByteStringLiteral(_)
            | Token::DoubleQuotedByteStringLiteral(_)
    )
}

impl Dialect for MySql {
    fn dialect(&self) -> TypeId {
        TypeId::of::<MySqlDialect>()
    }

    fn is_identifier_start(&self, ch: char) -> bool {
        BASE.is_identifier_start(ch)
    }

    fn is_identifier_part(&self, ch: char) -> bool {
        BASE.is_identifier_part(ch)
    }

    fn is_delimited_identifier_start(&self, ch: char) -> bool {
        ch == '`' || ch == '"' && self.modes.has(SqlModes::ANSI_QUOTES)
    }

    fn identifier_quote_style(&self, identifier: &str) -> Option<char> {
        BASE.identifier_quote_style(identifier)
    }

    fn supports_string_literal_backslash_escape(&self) -> bool {
        !self.modes.has(SqlModes::NO_BACKSLASH_ESCAPES)
    }

    fn parse_prefix(&self, parser: &mut Parser) -> Option<Result<Expr, ParserError>> {
        self.prefix(parser).transpose()
    }

    fn parse_infix(
        &self,
        parser: &mut Parser,
        expr: &Expr,
        _precedence: u8,
    ) -> Option<Result<Expr, ParserError>> {
        let binary = |parser: &mut Parser, op, level: u8| {
            parser.parse_subexpr(level).map(|right| Expr::BinaryOp {
                left: Box::new(expr.clone()),
                op,
                right: Box::new(right),
            })
        };
        if matches!(parser.peek_token_ref().token, Token::Overlap) {
            parser.next_token();
            return Some(binary(parser, BinaryOperator::And, precedence::AND));
        }
        match peek_word(parser)?.as_str() {
            "DIV" => {
                parser.next_token();
                Some(binary(
                    parser,
                    BinaryOperator::MyIntegerDivide,
                    precedence::MULTIPLY,
                ))
            }
            "MOD" => {
                parser.next_token();
                Some(binary(parser, BinaryOperator::Modulo, precedence::MULTIPLY))
            }
            "SOUNDS" => {
                parser.next_token();
                if let Err(error) = parser.expect_keyword_is(Keyword::LIKE) {
                    return Some(Err(error));
                }
                Some(
                    parser
                        .parse_subexpr(precedence::COMPARE)
                        .map(|right| form("SOUNDS_LIKE", vec![expr.clone(), right])),
                )
            }
            "MEMBER" => {
                parser.next_token();
                let _ = eat_word(parser, "OF");
                let array = parser
                    .expect_token(&Token::LParen)
                    .and_then(|_| parser.parse_expr())
                    .and_then(|array| parser.expect_token(&Token::RParen).map(|_| array));
                Some(array.map(|array| form("MEMBER_OF", vec![expr.clone(), array])))
            }
            _ => None,
        }
    }

    fn get_next_precedence(&self, parser: &Parser) -> Option<Result<u8, ParserError>> {
        let level = match &parser.peek_token_ref().token {
            Token::StringConcat if self.modes.has(SqlModes::PIPES_AS_CONCAT) => precedence::CONCAT,
            Token::StringConcat => precedence::OR,
            Token::Overlap => precedence::AND,
            Token::Assignment => precedence::ASSIGN,
            Token::Caret => precedence::BIT_XOR,
            Token::Ampersand => precedence::BIT_AND,
            Token::Pipe => precedence::BIT_OR,
            Token::ShiftLeft | Token::ShiftRight => precedence::SHIFT,
            Token::Plus | Token::Minus => precedence::ADD,
            Token::Mul | Token::Div | Token::Mod => precedence::MULTIPLY,
            Token::Arrow | Token::LongArrow => precedence::ARROW,
            Token::Eq
            | Token::Neq
            | Token::Lt
            | Token::LtEq
            | Token::Gt
            | Token::GtEq
            | Token::Spaceship => precedence::COMPARE,
            Token::Word(word) if word.quote_style.is_none() => {
                match word.value.to_ascii_uppercase().as_str() {
                    "OR" => precedence::OR,
                    "XOR" => precedence::XOR,
                    "AND" => precedence::AND,
                    "DIV" | "MOD" => precedence::MULTIPLY,
                    "SOUNDS" | "MEMBER" | "IS" | "LIKE" | "REGEXP" | "RLIKE" => precedence::COMPARE,
                    "COLLATE" => precedence::COLLATE,
                    "BETWEEN" | "IN" => precedence::COMPARE,
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(Ok(level))
    }

    fn prec_value(&self, prec: sqlparser::dialect::Precedence) -> u8 {
        use sqlparser::dialect::Precedence;
        match prec {
            Precedence::UnaryNot => precedence::NOT,
            other => BASE.prec_value(other),
        }
    }

    fn parse_statement(&self, parser: &mut Parser) -> Option<Result<Statement, ParserError>> {
        BASE.parse_statement(parser)
    }

    // What follows does not depend on the mode.

    fn supports_string_literal_concatenation(&self) -> bool {
        BASE.supports_string_literal_concatenation()
    }
    fn ignores_wildcard_escapes(&self) -> bool {
        BASE.ignores_wildcard_escapes()
    }
    fn supports_numeric_prefix(&self) -> bool {
        BASE.supports_numeric_prefix()
    }
    fn supports_bitwise_shift_operators(&self) -> bool {
        BASE.supports_bitwise_shift_operators()
    }
    fn supports_multiline_comment_hints(&self) -> bool {
        BASE.supports_multiline_comment_hints()
    }
    fn require_interval_qualifier(&self) -> bool {
        BASE.require_interval_qualifier()
    }
    fn supports_limit_comma(&self) -> bool {
        BASE.supports_limit_comma()
    }
    fn supports_create_table_select(&self) -> bool {
        BASE.supports_create_table_select()
    }
    fn supports_insert_set(&self) -> bool {
        BASE.supports_insert_set()
    }
    fn supports_user_host_grantee(&self) -> bool {
        BASE.supports_user_host_grantee()
    }
    fn is_table_factor_alias(&self, explicit: bool, kw: &Keyword, parser: &mut Parser) -> bool {
        BASE.is_table_factor_alias(explicit, kw, parser)
    }
    fn supports_table_hints(&self) -> bool {
        BASE.supports_table_hints()
    }
    fn requires_single_line_comment_whitespace(&self) -> bool {
        BASE.requires_single_line_comment_whitespace()
    }
    fn supports_match_against(&self) -> bool {
        BASE.supports_match_against()
    }
    fn supports_select_modifiers(&self) -> bool {
        BASE.supports_select_modifiers()
    }
    fn supports_set_names(&self) -> bool {
        BASE.supports_set_names()
    }
    fn supports_comma_separated_set_assignments(&self) -> bool {
        BASE.supports_comma_separated_set_assignments()
    }
    fn supports_update_order_by(&self) -> bool {
        BASE.supports_update_order_by()
    }
    fn supports_data_type_signed_suffix(&self) -> bool {
        BASE.supports_data_type_signed_suffix()
    }
    fn supports_cross_join_constraint(&self) -> bool {
        BASE.supports_cross_join_constraint()
    }
    fn supports_double_ampersand_operator(&self) -> bool {
        BASE.supports_double_ampersand_operator()
    }
    fn supports_binary_kw_as_cast(&self) -> bool {
        BASE.supports_binary_kw_as_cast()
    }
    fn supports_comment_optimizer_hint(&self) -> bool {
        BASE.supports_comment_optimizer_hint()
    }
    fn supports_constraint_keyword_without_name(&self) -> bool {
        BASE.supports_constraint_keyword_without_name()
    }
    fn supports_key_column_option(&self) -> bool {
        BASE.supports_key_column_option()
    }
    fn supports_group_by_with_modifier(&self) -> bool {
        true
    }
    fn supports_group_by_expr(&self) -> bool {
        true
    }
    fn supports_window_clause_named_window_reference(&self) -> bool {
        true
    }
}

/// The functions whose name must touch the parenthesis unless `IGNORE_SPACE`
/// is on.
const TIGHT: [&str; 35] = [
    "ADDDATE",
    "BIT_AND",
    "BIT_OR",
    "BIT_XOR",
    "CAST",
    "COUNT",
    "CURDATE",
    "CURTIME",
    "DATE_ADD",
    "DATE_SUB",
    "EXTRACT",
    "GROUP_CONCAT",
    "JSON_ARRAYAGG",
    "JSON_OBJECTAGG",
    "MAX",
    "MID",
    "MIN",
    "NOW",
    "POSITION",
    "SESSION_USER",
    "STD",
    "STDDEV",
    "STDDEV_POP",
    "STDDEV_SAMP",
    "SUBDATE",
    "SUBSTR",
    "SUBSTRING",
    "SUM",
    "SYSDATE",
    "SYSTEM_USER",
    "TRIM",
    "VARIANCE",
    "VAR_POP",
    "VAR_SAMP",
    "AVG",
];

/// A function name separated from its parenthesis, where the mode does not let
/// it be: the name, and whether a `*` follows.
pub fn loose_call<'t>(tokens: impl Iterator<Item = &'t Token>) -> Option<(String, bool)> {
    let tokens: Vec<&Token> = tokens
        .filter(|token| {
            !matches!(token, Token::Whitespace(space) if !matches!(
                space,
                sqlparser::tokenizer::Whitespace::Space
                    | sqlparser::tokenizer::Whitespace::Newline
                    | sqlparser::tokenizer::Whitespace::Tab
            ))
        })
        .collect();
    for (at, token) in tokens.iter().enumerate() {
        let Token::Word(word) = token else { continue };
        if word.quote_style.is_some()
            || !matches!(tokens.get(at + 1), Some(Token::Whitespace(_)))
            || !TIGHT.contains(&word.value.to_ascii_uppercase().as_str())
        {
            continue;
        }
        let mut rest = tokens[at + 1..]
            .iter()
            .filter(|token| !matches!(token, Token::Whitespace(_)));
        if rest.next() == Some(&&Token::LParen) {
            // After a dot or as a declared name it is an ordinary word.
            let named = tokens[..at]
                .iter()
                .rev()
                .find(|token| !matches!(token, Token::Whitespace(_)));
            if matches!(named, Some(Token::Period)) {
                continue;
            }
            return Some((word.value.clone(), rest.next() == Some(&&Token::Mul)));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(sql: &str, modes: u64) -> String {
        let dialect = MySql {
            modes: SqlModes(modes),
        };
        Parser::new(&dialect)
            .try_with_sql(sql)
            .and_then(|mut parser| parser.parse_expr())
            .map_or_else(|e| format!("error {e}"), |expr| shape(&expr))
    }

    /// The tree with every operator in parentheses.
    fn shape(expr: &Expr) -> String {
        match expr {
            Expr::BinaryOp { left, op, right } => {
                format!("({} {op} {})", shape(left), shape(right))
            }
            Expr::UnaryOp { op, expr } => format!("({op} {})", shape(expr)),
            other => other.to_string().replace(FORM, "#"),
        }
    }

    #[test]
    fn operators_bind_as_in_mysql() {
        assert_eq!(parsed("1 + 2 * 3 ^ 4", 0), "(1 + (2 * (3 ^ 4)))");
        assert_eq!(parsed("a OR b XOR c AND d", 0), "(a OR (b XOR (c AND d)))");
        assert_eq!(
            parsed("1 | 2 & 3 << 1 + 1", 0),
            "(1 | (2 & (3 << (1 + 1))))"
        );
        assert_eq!(parsed("7 DIV 2 + 1", 0), "((7 DIV 2) + 1)");
        assert_eq!(parsed("7 MOD 2 + 1", 0), "((7 % 2) + 1)");
        assert_eq!(parsed("a->'$.b' = 1", 0), "((a -> '$.b') = 1)");
        assert_eq!(parsed("NOT a = b", 0), "(NOT (a = b))");
        assert_eq!(parsed("! a = b", 0), "((NOT a) = b)");
        assert_eq!(
            parsed("NOT a = b", SqlModes::HIGH_NOT_PRECEDENCE),
            "((NOT a) = b)"
        );
        assert_eq!(parsed("a && b || c", 0), "((a AND b) || c)");
        assert_eq!(parsed("- 2 ^ 2", 0), "((- 2) ^ 2)");
        assert_eq!(parsed("a || b = c", 0), "(a || (b = c))");
        assert_eq!(
            parsed("a || b = c", SqlModes::PIPES_AS_CONCAT),
            "((a || b) = c)"
        );
    }

    #[test]
    fn the_mode_decides_what_double_quotes_hold() {
        assert_eq!(parsed("\"x\"", 0), "\"x\"");
        let ansi = MySql {
            modes: SqlModes(SqlModes::ANSI_QUOTES),
        };
        let expr = Parser::new(&ansi)
            .try_with_sql("\"x\"")
            .and_then(|mut parser| parser.parse_expr())
            .unwrap();
        assert!(matches!(expr, Expr::Identifier(_)));
    }

    #[test]
    fn forms_with_their_own_syntax() {
        for (sql, expected) in [
            ("INTERVAL(1, 2)", "#INTERVAL(1, 2)"),
            ("EXTRACT(YEAR_MONTH FROM d)", "#EXTRACT('YEAR_MONTH', d)"),
            ("CONVERT(a USING latin1)", "#CONVERT_USING(a, 'latin1')"),
            ("_latin1'x'", "#INTRODUCED('latin1', 'x')"),
            (
                "MATCH (a, b) AGAINST ('x' IN BOOLEAN MODE)",
                "#MATCH('BOOLEAN', 'x', a, b)",
            ),
            ("1 MEMBER OF (a)", "#MEMBER_OF(1, a)"),
        ] {
            assert_eq!(parsed(sql, 0), expected, "{sql}");
        }
    }
}

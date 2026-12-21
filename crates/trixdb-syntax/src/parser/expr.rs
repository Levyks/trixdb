//! Expressions, by precedence climbing.

use smol_str::{SmolStr, SmolStrBuilder};
use trixdb_core::{CharsetId, DbError, SqlModes};

use super::{Parser, Result, balance};
use crate::ast::*;
use crate::keyword::Kw;
use crate::lexer::{Dialect, Tk, Token, syntax_at};

/// Binding levels of MySQL, from its grammar.
mod mysql {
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

/// Binding levels of Oracle.
mod oracle {
    pub const OR: u8 = 5;
    pub const AND: u8 = 10;
    pub const NOT: u8 = 15;
    pub const IS: u8 = 17;
    pub const LIKE: u8 = 19;
    pub const COMPARE: u8 = 20;
    /// `+`, `-` and `||` share a level.
    pub const ADD: u8 = 30;
    pub const MULTIPLY: u8 = 40;
    pub const ZONE: u8 = 41;
    pub const COLLATE: u8 = 42;
}

/// The operands of `BETWEEN`, on the same level in both.
const COMPARE: u8 = 20;

/// Functions MySQL knows only when nothing separates the name from the
/// parenthesis.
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

fn unary(op: UnaryOperator, expr: Expr) -> Expr {
    Expr::UnaryOp {
        op,
        expr: Box::new(expr),
    }
}

impl Parser<'_> {
    pub fn parse_expr(&mut self) -> Result<Expr> {
        self.subexpr(0)
    }

    /// An expression of operators that bind tighter than `min`.
    fn subexpr(&mut self, min: u8) -> Result<Expr> {
        self.nested(|parser| {
            let outer = std::mem::take(&mut parser.height);
            let first = parser.prefix()?;
            parser.rise(parser.height + 1)?;
            let expr = parser.operators(first, min)?;
            parser.height = parser.height.max(outer);
            Ok(expr)
        })
    }

    fn boxed(&mut self, min: u8) -> Result<Box<Expr>> {
        self.subexpr(min).map(Box::new)
    }

    /// Extend `left`, whose height is the parser's, with the operators that
    /// bind tighter than `min`.
    fn operators(&mut self, mut left: Expr, min: u8) -> Result<Expr> {
        loop {
            let level = self.level();
            if level <= min {
                return Ok(left);
            }
            if self.is_and_or(level) {
                left = self.chain(left, level)?;
                continue;
            }
            // The operands raise the height from that of `left`.
            left = self.operator(left, level)?;
            self.rise(self.height + 1)?;
        }
    }

    /// How tight the operator at the cursor binds; zero for none.
    fn level(&self) -> u8 {
        let token = self.peek();
        let next = || self.nth(1).kw;
        match self.dialect {
            Dialect::Oracle => match token.kind {
                Tk::Eq | Tk::Ne | Tk::Lt | Tk::LtEq | Tk::Gt | Tk::GtEq => oracle::COMPARE,
                Tk::Plus | Tk::Minus | Tk::Concat => oracle::ADD,
                Tk::Star | Tk::Slash => oracle::MULTIPLY,
                Tk::Word => match token.kw {
                    Kw::Or => oracle::OR,
                    Kw::And => oracle::AND,
                    Kw::Is => oracle::IS,
                    Kw::Like => oracle::LIKE,
                    Kw::Between | Kw::In => oracle::COMPARE,
                    Kw::Not => match next() {
                        Kw::Like => oracle::LIKE,
                        Kw::Between | Kw::In => oracle::COMPARE,
                        _ => 0,
                    },
                    Kw::At if matches!(next(), Kw::Time | Kw::Local) => oracle::ZONE,
                    Kw::Collate => oracle::COLLATE,
                    _ => 0,
                },
                _ => 0,
            },
            Dialect::MySql(modes) => match token.kind {
                Tk::Concat if modes.has(SqlModes::PIPES_AS_CONCAT) => mysql::CONCAT,
                Tk::Concat => mysql::OR,
                Tk::AndAnd => mysql::AND,
                Tk::Assign => mysql::ASSIGN,
                Tk::Caret => mysql::BIT_XOR,
                Tk::Amp => mysql::BIT_AND,
                Tk::Pipe => mysql::BIT_OR,
                Tk::ShiftLeft | Tk::ShiftRight => mysql::SHIFT,
                Tk::Plus | Tk::Minus => mysql::ADD,
                Tk::Star | Tk::Slash | Tk::Percent => mysql::MULTIPLY,
                Tk::Arrow | Tk::LongArrow => mysql::ARROW,
                Tk::Eq | Tk::Ne | Tk::Lt | Tk::LtEq | Tk::Gt | Tk::GtEq | Tk::NullSafeEq => {
                    mysql::COMPARE
                }
                Tk::Word => match token.kw {
                    Kw::Or => mysql::OR,
                    Kw::Xor => mysql::XOR,
                    Kw::And => mysql::AND,
                    Kw::Div | Kw::Mod => mysql::MULTIPLY,
                    Kw::Is | Kw::Like | Kw::Regexp | Kw::Rlike | Kw::Between | Kw::In => {
                        mysql::COMPARE
                    }
                    Kw::Sounds if next() == Kw::Like => mysql::COMPARE,
                    Kw::Member if next() == Kw::Of || self.nth(1).kind == Tk::LParen => {
                        mysql::COMPARE
                    }
                    Kw::Not => match next() {
                        Kw::Like | Kw::Regexp | Kw::Rlike | Kw::Between | Kw::In => mysql::COMPARE,
                        _ => 0,
                    },
                    Kw::Collate => mysql::COLLATE,
                    _ => 0,
                },
                _ => 0,
            },
        }
    }

    fn is_and_or(&self, level: u8) -> bool {
        const { assert!(mysql::OR == oracle::OR && mysql::AND == oracle::AND) };
        level == mysql::AND || level == mysql::OR && self.is_kw(Kw::Or)
    }

    /// `left AND a AND b ...`, or the same with `OR`.
    fn chain(&mut self, left: Expr, level: u8) -> Result<Expr> {
        let op = if level == mysql::AND {
            BinaryOperator::And
        } else {
            BinaryOperator::Or
        };
        let join = |left, right| Expr::BinaryOp {
            left: Box::new(left),
            op,
            right: Box::new(right),
        };
        let first = std::mem::take(&mut self.height);
        self.at += 1;
        let right = self.subexpr(level)?;
        let height = std::mem::take(&mut self.height);
        if self.level() != level || !self.is_and_or(level) {
            self.rise(first.max(height) + 1)?;
            return Ok(join(left, right));
        }
        let mut operands = vec![(left, first), (right, height)];
        while self.level() == level && self.is_and_or(level) {
            self.at += 1;
            let operand = self.subexpr(level)?;
            operands.push((operand, std::mem::take(&mut self.height)));
        }
        let (expr, height) = balance(operands, 1, join);
        self.rise(height)?;
        Ok(expr)
    }

    fn operator(&mut self, left: Expr, level: u8) -> Result<Expr> {
        let token = self.advance();
        let left = Box::new(left);
        let op = match token.kind {
            Tk::Eq => BinaryOperator::Eq,
            Tk::Ne => BinaryOperator::NotEq,
            Tk::Lt => BinaryOperator::Lt,
            Tk::LtEq => BinaryOperator::LtEq,
            Tk::Gt => BinaryOperator::Gt,
            Tk::GtEq => BinaryOperator::GtEq,
            Tk::NullSafeEq => BinaryOperator::Spaceship,
            Tk::Plus => BinaryOperator::Plus,
            Tk::Minus => BinaryOperator::Minus,
            Tk::Star => BinaryOperator::Multiply,
            Tk::Slash => BinaryOperator::Divide,
            Tk::Percent => BinaryOperator::Modulo,
            Tk::Concat => BinaryOperator::StringConcat,
            Tk::Caret => BinaryOperator::BitwiseXor,
            Tk::Amp => BinaryOperator::BitwiseAnd,
            Tk::Pipe => BinaryOperator::BitwiseOr,
            Tk::ShiftLeft => BinaryOperator::ShiftLeft,
            Tk::ShiftRight => BinaryOperator::ShiftRight,
            Tk::Arrow => BinaryOperator::Arrow,
            Tk::LongArrow => BinaryOperator::LongArrow,
            // Assignments nest to the right.
            Tk::Assign => {
                return Ok(Expr::BinaryOp {
                    left,
                    op: BinaryOperator::Assignment,
                    right: self.boxed(level - 1)?,
                });
            }
            _ => match token.kw {
                Kw::Xor => BinaryOperator::Xor,
                Kw::Div => BinaryOperator::IntegerDivide,
                Kw::Mod => BinaryOperator::Modulo,
                _ => return self.word_operator(left, token, level),
            },
        };
        if op.is_comparison()
            && self.nth(1).kind == Tk::LParen
            && let kw @ (Kw::Any | Kw::Some | Kw::All) = self.kw()
        {
            self.at += 1;
            return self.quantified(left, op, kw == Kw::All);
        }
        Ok(Expr::BinaryOp {
            left,
            op,
            right: self.boxed(level)?,
        })
    }

    /// The parenthesized subquery or list after `ANY`, `SOME` or `ALL`.
    fn quantified(&mut self, left: Box<Expr>, op: BinaryOperator, all: bool) -> Result<Expr> {
        self.expect(Tk::LParen)?;
        let right = if self.starts_query() {
            Expr::Subquery(Box::new(self.parse_query()?))
        } else {
            Expr::Tuple(self.comma_separated(Self::parse_expr)?)
        };
        self.expect(Tk::RParen)?;
        Ok(Expr::Quantified {
            left,
            op,
            all,
            right: Box::new(right),
        })
    }

    fn word_operator(&mut self, expr: Box<Expr>, mut token: Token, level: u8) -> Result<Expr> {
        let negated = token.is(Kw::Not);
        if negated {
            token = self.advance();
        }
        Ok(match token.kw {
            Kw::Is => {
                let negated = self.eat_kw(Kw::Not);
                let kw = self.kw();
                let test = match (kw, negated) {
                    (Kw::Null, false) => Expr::IsNull(expr),
                    (Kw::Null, true) => Expr::IsNotNull(expr),
                    (Kw::True, false) => Expr::IsTrue(expr),
                    (Kw::True, true) => Expr::IsNotTrue(expr),
                    (Kw::False, false) => Expr::IsFalse(expr),
                    (Kw::False, true) => Expr::IsNotFalse(expr),
                    (Kw::Unknown, false) => Expr::IsUnknown(expr),
                    (Kw::Unknown, true) => Expr::IsNotUnknown(expr),
                    _ => {
                        return Err(self.expected("[NOT] NULL, TRUE, FALSE or UNKNOWN after IS"));
                    }
                };
                self.at += 1;
                test
            }
            Kw::Between => {
                let low = self.boxed(COMPARE)?;
                self.expect_kw(Kw::And)?;
                Expr::Between {
                    expr,
                    negated,
                    low,
                    high: self.boxed(COMPARE)?,
                }
            }
            Kw::In => {
                self.expect(Tk::LParen)?;
                let set = if self.starts_query() {
                    Expr::InSubquery {
                        expr,
                        subquery: Box::new(self.parse_query()?),
                        negated,
                    }
                } else {
                    Expr::InList {
                        expr,
                        list: self.comma_separated(Self::parse_expr)?,
                        negated,
                    }
                };
                self.expect(Tk::RParen)?;
                set
            }
            Kw::Like => {
                let pattern = self.boxed(level)?;
                let escape = if self.eat_kw(Kw::Escape) {
                    Some(self.boxed(level)?)
                } else {
                    None
                };
                Expr::Like {
                    negated,
                    fold: false,
                    expr,
                    pattern,
                    escape,
                }
            }
            Kw::Regexp | Kw::Rlike => Expr::RLike {
                negated,
                expr,
                pattern: self.boxed(level)?,
            },
            Kw::Sounds => {
                self.expect_kw(Kw::Like)?;
                let right = self.subexpr(level)?;
                Expr::MySql(Box::new(MySqlExpr::SoundsLike { left: *expr, right }))
            }
            Kw::Member => {
                let _ = self.eat_kw(Kw::Of);
                self.expect(Tk::LParen)?;
                let array = self.parse_expr()?;
                self.expect(Tk::RParen)?;
                Expr::MySql(Box::new(MySqlExpr::MemberOf {
                    value: *expr,
                    array,
                }))
            }
            Kw::At => {
                let time_zone = if self.eat_kw(Kw::Local) {
                    None
                } else {
                    self.expect_kws(&[Kw::Time, Kw::Zone])?;
                    Some(self.boxed(level)?)
                };
                Expr::AtTimeZone {
                    timestamp: expr,
                    time_zone,
                }
            }
            Kw::Collate => Expr::Collate {
                expr,
                collation: self.parse_object_name()?,
            },
            _ => return Err(self.expected_at("an operator", token)),
        })
    }

    fn prefix(&mut self) -> Result<Expr> {
        let token = self.peek();
        let mysql = self.dialect.is_mysql();
        match token.kind {
            Tk::Number
            | Tk::Hex
            | Tk::Bits
            | Tk::Bind
            | Tk::Quoting
            | Tk::NationalQuoting
            | Tk::Unicode => self.parse_value().map(Expr::Value),
            Tk::String | Tk::National => self.string().map(Expr::Value),
            Tk::Word => self.word_prefix(token),
            Tk::QuotedName => self.name_or_call(),
            Tk::LParen => self.group(),
            Tk::Plus | Tk::Minus => {
                self.at += 1;
                let op = if token.kind == Tk::Plus {
                    UnaryOperator::Plus
                } else {
                    UnaryOperator::Minus
                };
                let level = if mysql {
                    mysql::UNARY
                } else {
                    oracle::MULTIPLY
                };
                Ok(unary(op, self.subexpr(level)?))
            }
            Tk::Bang if mysql => {
                self.at += 1;
                Ok(unary(UnaryOperator::Not, self.subexpr(mysql::UNARY)?))
            }
            Tk::Tilde if mysql => {
                self.at += 1;
                Ok(unary(
                    UnaryOperator::BitwiseNot,
                    self.subexpr(mysql::UNARY)?,
                ))
            }
            Tk::LBrace if mysql => self.odbc(),
            _ => Err(self.expected("an expression")),
        }
    }

    /// A character literal; MySQL joins the ones right after it.
    fn string(&mut self) -> Result<Value> {
        let first = self.parse_value()?;
        if !self.dialect.is_mysql() || self.kind() != Tk::String {
            return Ok(first);
        }
        let mut whole = SmolStrBuilder::new();
        whole.push_str(first.as_string().map_or("", SmolStr::as_str));
        while self.kind() == Tk::String {
            whole.push_str(&self.parse_string()?);
        }
        let whole = whole.finish();
        Ok(match first {
            Value::National(_) => Value::National(whole),
            _ => Value::String(whole),
        })
    }

    /// `{d '...'}`, `{t '...'}`, `{ts '...'}` and `{fn call}`.
    fn odbc(&mut self) -> Result<Expr> {
        self.at += 1;
        let kind = self.parse_ident()?;
        let expr = if kind.is_word("fn") {
            self.parse_expr()?
        } else {
            let kind = if kind.is_word("d") {
                TemporalKind::Date
            } else if kind.is_word("t") {
                TemporalKind::Time
            } else if kind.is_word("ts") {
                TemporalKind::Timestamp
            } else {
                return Err(self.expected("d, t, ts or fn after {"));
            };
            Expr::TypedString {
                kind,
                value: self.parse_value()?,
            }
        };
        self.expect(Tk::RBrace)?;
        Ok(expr)
    }

    /// What an opening parenthesis starts.
    fn group(&mut self) -> Result<Expr> {
        self.expect(Tk::LParen)?;
        if self.starts_query() {
            let query = self.parse_query()?;
            self.expect(Tk::RParen)?;
            return Ok(Expr::Subquery(Box::new(query)));
        }
        let first = self.parse_expr()?;
        if self.eat(Tk::RParen) {
            return Ok(Expr::Nested(Box::new(first)));
        }
        let mut items = vec![first];
        while self.eat(Tk::Comma) {
            items.push(self.parse_expr()?);
        }
        self.expect(Tk::RParen)?;
        Ok(Expr::Tuple(items))
    }

    /// Whether a query starts here. Parentheses may open an expression as
    /// well: they hold a query when a set operator follows them.
    pub(super) fn starts_query(&self) -> bool {
        match self.peek() {
            token if matches!(token.kw, Kw::Select | Kw::With) => true,
            token if token.kind == Tk::LParen => {
                let mut inner = 1;
                while self.nth(inner).kind == Tk::LParen {
                    inner += 1;
                }
                matches!(self.nth(inner).kw, Kw::Select | Kw::With)
                    && self.set_operator(self.nth(self.after_group(0))).is_some()
            }
            _ => false,
        }
    }

    /// Words both vendors reserve and that start no expression.
    fn is_reserved(kw: Kw) -> bool {
        matches!(
            kw,
            Kw::Select
                | Kw::From
                | Kw::Where
                | Kw::Group
                | Kw::Having
                | Kw::Order
                | Kw::Union
                | Kw::And
                | Kw::Or
                | Kw::Then
                | Kw::When
                | Kw::Else
                | Kw::Is
                | Kw::Into
                | Kw::Between
                | Kw::Like
                | Kw::In
                | Kw::By
                | Kw::As
                | Kw::On
        )
    }

    fn word_prefix(&mut self, token: Token) -> Result<Expr> {
        let next = self.nth(1);
        let call = next.kind == Tk::LParen;
        if self.dialect.is_mysql()
            && let Some(expr) = self.mysql_prefix(token, next)?
        {
            return Ok(expr);
        }
        match token.kw {
            Kw::Null | Kw::True | Kw::False => return self.parse_value().map(Expr::Value),
            Kw::Case => return self.case(),
            Kw::Not => {
                self.at += 1;
                if self.is_kw(Kw::Exists) && self.nth(1).kind == Tk::LParen {
                    return self.exists(true);
                }
                let high = self.dialect.has(SqlModes::HIGH_NOT_PRECEDENCE);
                const { assert!(mysql::NOT == oracle::NOT) };
                let level = if high { mysql::UNARY } else { mysql::NOT };
                return Ok(unary(UnaryOperator::Not, self.subexpr(level)?));
            }
            Kw::Exists if call => return self.exists(false),
            Kw::Cast if call => return self.cast(),
            Kw::Extract if call && self.nth(3).is(Kw::From) => return self.extract(),
            Kw::Position if call => return self.position_call(),
            Kw::Trim if call => return self.trim(),
            Kw::Date | Kw::Time | Kw::Timestamp if next.kind == Tk::String => {
                self.at += 1;
                return Ok(Expr::TypedString {
                    kind: match token.kw {
                        Kw::Date => TemporalKind::Date,
                        Kw::Time => TemporalKind::Time,
                        _ => TemporalKind::Timestamp,
                    },
                    value: self.parse_value()?,
                });
            }
            Kw::Interval
                if matches!(next.kind, Tk::String | Tk::Quoting | Tk::Number | Tk::Bind) =>
            {
                return self.interval();
            }
            Kw::CurrentDate
            | Kw::CurrentTime
            | Kw::CurrentTimestamp
            | Kw::Localtime
            | Kw::Localtimestamp
                if !call && next.kind != Tk::Period =>
            {
                let name = self.parse_ident()?;
                return Ok(Expr::Function(Box::new(Function {
                    args: FunctionArguments::None,
                    ..Function::call(name, Vec::new())
                })));
            }
            Kw::Prior if self.connect_by => {
                self.at += 1;
                return Ok(Expr::Prior(self.boxed(oracle::ADD)?));
            }
            Kw::ConnectByRoot if !call || self.dialect.is_oracle() => {
                self.at += 1;
                return Ok(Expr::ConnectByRoot(self.boxed(oracle::MULTIPLY)?));
            }
            kw if Self::is_reserved(kw) => return Err(self.expected("an expression")),
            _ => {}
        }
        self.name_or_call()
    }

    /// A column, or a call of a function by its possibly qualified name.
    fn name_or_call(&mut self) -> Result<Expr> {
        let head = self.peek();
        let first = self.parse_ident()?;
        if self.kind() != Tk::Period {
            if self.kind() == Tk::LParen && !self.outer_join_mark() {
                self.check_tight(head)?;
                return self.call(first.into(), head.kw);
            }
            return Ok(self.maybe_outer(Expr::Identifier(first)));
        }
        let mut parts = Vec::with_capacity(2);
        parts.push(first);
        while self.eat(Tk::Period) {
            parts.push(self.parse_ident()?);
        }
        if self.kind() == Tk::LParen && !self.outer_join_mark() {
            return self.call(parts.into(), Kw::None);
        }
        Ok(self.maybe_outer(Expr::CompoundIdentifier(parts)))
    }

    /// Whether Oracle's `(+)` follows.
    fn outer_join_mark(&self) -> bool {
        self.dialect.is_oracle()
            && self.nth(1).kind == Tk::Plus
            && self.nth(2).kind == Tk::RParen
            && self.kind() == Tk::LParen
    }

    fn maybe_outer(&mut self, column: Expr) -> Expr {
        if self.outer_join_mark() {
            self.at += 3;
            return Expr::OuterJoin(Box::new(column));
        }
        column
    }

    /// Refuse a MySQL function name that white space separates from its
    /// parenthesis, where the server would take it for a stored function.
    fn check_tight(&self, name: Token) -> Result<()> {
        let open = self.peek();
        if open.start == name.end
            || !self.dialect.is_mysql()
            || self.dialect.has(SqlModes::IGNORE_SPACE)
        {
            return Ok(());
        }
        let gap = &self.sql[name.end as usize..open.start as usize];
        let text = self.text(name);
        if gap.trim().len() == gap.len()
            || !TIGHT.iter().any(|tight| tight.eq_ignore_ascii_case(text))
        {
            return Ok(());
        }
        if self.nth(1).kind == Tk::Star {
            return Err(DbError::Syntax(format!(
                "`{text}` must touch its parenthesis"
            )));
        }
        Err(DbError::Mysql {
            code: 1630,
            message: format!(
                "FUNCTION {text} does not exist. Check the 'Function Name Parsing and \
                 Resolution' section in the Reference Manual"
            ),
        })
    }

    fn case(&mut self) -> Result<Expr> {
        self.expect_kw(Kw::Case)?;
        let operand = if self.is_kw(Kw::When) {
            None
        } else {
            Some(self.boxed(0)?)
        };
        let mut conditions = Vec::with_capacity(1);
        self.expect_kw(Kw::When)?;
        loop {
            let condition = self.parse_expr()?;
            self.expect_kw(Kw::Then)?;
            conditions.push(CaseWhen {
                condition,
                result: self.parse_expr()?,
            });
            if !self.eat_kw(Kw::When) {
                break;
            }
        }
        let else_result = if self.eat_kw(Kw::Else) {
            Some(self.boxed(0)?)
        } else {
            None
        };
        self.expect_kw(Kw::End)?;
        Ok(Expr::Case {
            operand,
            conditions,
            else_result,
        })
    }

    fn exists(&mut self, negated: bool) -> Result<Expr> {
        self.expect_kw(Kw::Exists)?;
        self.expect(Tk::LParen)?;
        let subquery = Box::new(self.parse_query()?);
        self.expect(Tk::RParen)?;
        Ok(Expr::Exists { subquery, negated })
    }

    fn cast(&mut self) -> Result<Expr> {
        self.check_call_gap()?;
        self.at += 2;
        let mut expr = self.parse_expr()?;
        let mysql = self.dialect.is_mysql();
        if mysql && self.eat_kws(&[Kw::At, Kw::Time, Kw::Zone]) {
            let _ = self.eat_kw(Kw::Interval);
            expr = Expr::AtTimeZone {
                timestamp: Box::new(expr),
                time_zone: Some(self.boxed(0)?),
            };
        }
        self.expect_kw(Kw::As)?;
        let data_type = Box::new(self.parse_cast_type()?);
        let array = mysql && self.eat_kw(Kw::Array);
        self.expect(Tk::RParen)?;
        Ok(Expr::Cast {
            expr: Box::new(expr),
            data_type,
            array,
        })
    }

    /// [`Self::check_tight`] before the name is taken.
    fn check_call_gap(&mut self) -> Result<()> {
        let name = self.advance();
        let checked = self.check_tight(name);
        self.at -= 1;
        checked
    }

    fn extract(&mut self) -> Result<Expr> {
        self.check_call_gap()?;
        self.at += 2;
        let field = self.parse_field()?;
        self.expect_kw(Kw::From)?;
        let expr = self.boxed(0)?;
        self.expect(Tk::RParen)?;
        Ok(Expr::Extract { field, expr })
    }

    /// `POSITION(a IN b)`, or a function of that name.
    fn position_call(&mut self) -> Result<Expr> {
        self.check_call_gap()?;
        let start = self.at;
        self.at += 2;
        if self.kind() != Tk::RParen {
            let expr = self.boxed(COMPARE)?;
            if self.eat_kw(Kw::In) {
                let r#in = self.boxed(0)?;
                self.expect(Tk::RParen)?;
                return Ok(Expr::Position { expr, r#in });
            }
        }
        // Read again: the first argument may go on with looser operators.
        self.rewind(start);
        self.name_or_call()
    }

    fn trim(&mut self) -> Result<Expr> {
        self.check_call_gap()?;
        self.at += 2;
        let side = match self.kw() {
            Kw::Both => Some(TrimSide::Both),
            Kw::Leading => Some(TrimSide::Leading),
            Kw::Trailing => Some(TrimSide::Trailing),
            _ => None,
        };
        // A column may have the name of a side.
        let side = side.filter(|_| !matches!(self.nth(1).kind, Tk::RParen | Tk::Period));
        if side.is_some() {
            self.at += 1;
        }
        let trimmed = if side.is_some() && self.eat_kw(Kw::From) {
            Expr::Trim {
                side,
                what: None,
                expr: self.boxed(0)?,
            }
        } else {
            let first = self.boxed(0)?;
            if self.eat_kw(Kw::From) {
                Expr::Trim {
                    side,
                    what: Some(first),
                    expr: self.boxed(0)?,
                }
            } else {
                Expr::Trim {
                    side,
                    what: None,
                    expr: first,
                }
            }
        };
        self.expect(Tk::RParen)?;
        Ok(trimmed)
    }

    /// The word of a date and time field.
    fn parse_field(&mut self) -> Result<DateTimeField> {
        let token = self.peek();
        if token.kind != Tk::Word {
            return Err(self.expected("date/time field"));
        }
        self.at += 1;
        Ok(match token.kw {
            Kw::Second => DateTimeField::Second,
            Kw::Minute => DateTimeField::Minute,
            Kw::Hour => DateTimeField::Hour,
            Kw::Day => DateTimeField::Day,
            Kw::Week => DateTimeField::Week,
            Kw::Month => DateTimeField::Month,
            Kw::Quarter => DateTimeField::Quarter,
            Kw::Year => DateTimeField::Year,
            _ => {
                let text = self.text(token);
                if text.eq_ignore_ascii_case("MICROSECOND")
                    || self.dialect.is_mysql() && text.eq_ignore_ascii_case("FRAC_SECOND")
                {
                    DateTimeField::Microsecond
                } else {
                    DateTimeField::Named(text.to_ascii_uppercase().into())
                }
            }
        })
    }

    /// `INTERVAL value field`, the value and the fields of each dialect.
    fn interval(&mut self) -> Result<Expr> {
        self.expect_kw(Kw::Interval)?;
        if self.dialect.is_mysql() {
            return self.mysql_interval();
        }
        let value = self.parse_value().map(Expr::Value)?;
        self.height = self.height.max(1);
        let leading_field = Some(self.parse_field()?);
        let (mut leading_precision, mut fraction) = (None, None);
        if self.eat(Tk::LParen) {
            leading_precision = Some(self.parse_uint()?);
            if leading_field == Some(DateTimeField::Second) && self.eat(Tk::Comma) {
                fraction = Some(self.parse_uint()?);
            }
            self.expect(Tk::RParen)?;
        }
        let mut last_field = None;
        if self.eat_kw(Kw::To) {
            let field = self.parse_field()?;
            if field == DateTimeField::Second && self.eat(Tk::LParen) {
                fraction = Some(self.parse_uint()?);
                self.expect(Tk::RParen)?;
            }
            last_field = Some(field);
        }
        Ok(Expr::Interval(Box::new(Interval {
            value,
            leading_field,
            leading_precision,
            last_field,
            fractional_seconds_precision: fraction,
        })))
    }

    /// `INTERVAL expr unit`, or the function `INTERVAL(n, a, b, ...)`.
    fn mysql_interval(&mut self) -> Result<Expr> {
        let value = if self.kind() == Tk::LParen && !matches!(self.nth(1).kw, Kw::Select | Kw::With)
        {
            let outer = std::mem::take(&mut self.height);
            self.at += 1;
            let first = self.parse_expr()?;
            if self.eat(Tk::Comma) {
                let mut args = vec![first];
                args.extend(self.comma_separated(Self::parse_expr)?);
                self.expect(Tk::RParen)?;
                self.height = self.height.max(outer);
                return Ok(Expr::MySql(Box::new(MySqlExpr::IntervalIndex(args))));
            }
            self.expect(Tk::RParen)?;
            self.rise(self.height + 1)?;
            let value = self.operators(Expr::Nested(Box::new(first)), 0)?;
            self.height = self.height.max(outer);
            value
        } else {
            self.parse_expr()?
        };
        Ok(Expr::Interval(Box::new(Interval {
            value,
            leading_field: Some(self.mysql_unit("an interval unit")?),
            leading_precision: None,
            last_field: None,
            fractional_seconds_precision: None,
        })))
    }

    fn mysql_unit(&mut self, what: &str) -> Result<DateTimeField> {
        let token = self.peek();
        let unit = self.parse_field()?;
        let known = match &unit {
            DateTimeField::Named(name) => MYSQL_UNITS.contains(&name.as_str()),
            _ => true,
        };
        if known {
            return Ok(unit);
        }
        Err(self.expected_at(what, token))
    }

    /// The expressions only MySQL starts with a word; nothing taken for none.
    fn mysql_prefix(&mut self, token: Token, next: Token) -> Result<Option<Expr>> {
        let call = next.kind == Tk::LParen;
        let mysql = |expr| Ok(Some(Expr::MySql(Box::new(expr))));
        if token.kw == Kw::None {
            let text = self.text(token);
            if matches!(next.kind, Tk::String | Tk::Hex | Tk::Bits)
                && let Some(charset) = text.strip_prefix('_')
                && CharsetId::from_name(charset).is_some()
            {
                self.at += 1;
                let value = self.string()?;
                return mysql(MySqlExpr::Introduced {
                    charset: charset.to_lowercase().into(),
                    value,
                });
            }
            return Ok(None);
        }
        match token.kw {
            Kw::Interval => return self.interval().map(Some),
            Kw::Binary => {
                // `BINARY x` is an operator; on its own the word is a type.
                if matches!(next.kind, Tk::Comma | Tk::RParen | Tk::End | Tk::Semicolon) {
                    return Ok(None);
                }
                self.at += 1;
                return Ok(Some(Expr::Cast {
                    expr: self.boxed(mysql::COLLATE)?,
                    data_type: Box::new(DataType::Binary(None)),
                    array: false,
                }));
            }
            Kw::Match => {
                self.at += 1;
                let columns = if self.eat(Tk::LParen) {
                    let columns = self.comma_separated(Self::parse_expr)?;
                    self.expect(Tk::RParen)?;
                    columns
                } else {
                    self.comma_separated(|parser| parser.subexpr(mysql::UNARY))?
                };
                return self
                    .against(columns)
                    .map(|form| Some(Expr::MySql(Box::new(form))));
            }
            _ if !call => return Ok(None),
            Kw::Convert => {
                self.at += 2;
                let expr = self.parse_expr()?;
                if self.eat_kw(Kw::Using) {
                    let charset = if self.kind() == Tk::String {
                        self.parse_string()?
                    } else {
                        self.parse_ident()?.value
                    };
                    self.expect(Tk::RParen)?;
                    return mysql(MySqlExpr::ConvertUsing { expr, charset });
                }
                self.expect(Tk::Comma)?;
                let data_type = Box::new(self.parse_cast_type()?);
                self.expect(Tk::RParen)?;
                return Ok(Some(Expr::Cast {
                    expr: Box::new(expr),
                    data_type,
                    array: false,
                }));
            }
            Kw::Char => {
                self.at += 2;
                let args = self.comma_separated(Self::parse_expr)?;
                let charset = if self.eat_kw(Kw::Using) {
                    Some(self.parse_ident()?.value.to_lowercase().into())
                } else {
                    None
                };
                self.expect(Tk::RParen)?;
                return mysql(MySqlExpr::Char { args, charset });
            }
            Kw::WeightString => {
                self.at += 2;
                let expr = self.parse_expr()?;
                let mut cut = None;
                if self.eat_kw(Kw::As) {
                    let binary = self.eat_kw(Kw::Binary);
                    if !binary {
                        self.expect_kw(Kw::Char)?;
                    }
                    self.expect(Tk::LParen)?;
                    cut = Some((self.parse_uint()?, binary));
                    self.expect(Tk::RParen)?;
                }
                self.expect(Tk::RParen)?;
                return mysql(MySqlExpr::WeightString { expr, cut });
            }
            Kw::GetFormat => {
                self.at += 2;
                let kind = self.parse_ident()?;
                self.expect(Tk::Comma)?;
                let style = self.parse_expr()?;
                self.expect(Tk::RParen)?;
                return mysql(MySqlExpr::GetFormat { kind, style });
            }
            Kw::Timestampadd | Kw::Timestampdiff => {
                self.at += 2;
                let unit = self.timestamp_unit()?;
                self.expect(Tk::Comma)?;
                let first = self.parse_expr()?;
                self.expect(Tk::Comma)?;
                let second = self.parse_expr()?;
                self.expect(Tk::RParen)?;
                return mysql(if token.is(Kw::Timestampadd) {
                    MySqlExpr::TimestampAdd {
                        unit,
                        amount: first,
                        instant: second,
                    }
                } else {
                    MySqlExpr::TimestampDiff {
                        unit,
                        from: first,
                        to: second,
                    }
                });
            }
            Kw::Extract => {
                self.check_call_gap()?;
                self.at += 2;
                let field = self.mysql_unit("a time unit")?;
                self.expect_kw(Kw::From)?;
                let expr = self.boxed(0)?;
                self.expect(Tk::RParen)?;
                return Ok(Some(Expr::Extract { field, expr }));
            }
            Kw::JsonValue => return self.mysql_json_value().map(Some),
            Kw::Row => {
                self.at += 1;
                let items = self.parenthesized(Self::parse_expr)?;
                return Ok(Some(Expr::Tuple(items)));
            }
            _ => {}
        }
        Ok(None)
    }

    /// The unit of `TIMESTAMPADD`: a single one, with or without `SQL_TSI_`.
    fn timestamp_unit(&mut self) -> Result<DateTimeField> {
        const PREFIX: &str = "SQL_TSI_";
        let token = self.peek();
        let text = self.text(token);
        let bare = match text.get(..PREFIX.len()) {
            Some(prefix) if prefix.eq_ignore_ascii_case(PREFIX) => &text[PREFIX.len()..],
            _ => text,
        };
        let unit = match Kw::of(bare) {
            Kw::Second => DateTimeField::Second,
            Kw::Minute => DateTimeField::Minute,
            Kw::Hour => DateTimeField::Hour,
            Kw::Day => DateTimeField::Day,
            Kw::Week => DateTimeField::Week,
            Kw::Month => DateTimeField::Month,
            Kw::Quarter => DateTimeField::Quarter,
            Kw::Year => DateTimeField::Year,
            _ if bare.eq_ignore_ascii_case("MICROSECOND")
                || bare.eq_ignore_ascii_case("FRAC_SECOND") =>
            {
                DateTimeField::Microsecond
            }
            _ => return Err(self.expected("a time unit")),
        };
        self.at += 1;
        Ok(unit)
    }

    fn mysql_json_value(&mut self) -> Result<Expr> {
        self.at += 2;
        let document = self.parse_expr()?;
        self.expect(Tk::Comma)?;
        let path = self.parse_expr()?;
        let returning = if self.eat_kw(Kw::Returning) {
            Some(Box::new(self.parse_cast_type()?))
        } else {
            None
        };
        let (mut on_empty, mut on_error) = (JsonFallback::Null, JsonFallback::Null);
        for _ in 0..2 {
            let Some(fallback) = self.json_fallback()? else {
                break;
            };
            self.expect_kw(Kw::On)?;
            if self.eat_kw(Kw::Empty) {
                on_empty = fallback;
            } else {
                self.expect_kw(Kw::Error)?;
                on_error = fallback;
            }
        }
        self.expect(Tk::RParen)?;
        let call = Expr::MySql(Box::new(MySqlExpr::JsonValue {
            document,
            path,
            on_empty,
            on_error,
        }));
        Ok(match returning {
            Some(data_type) => Expr::Cast {
                expr: Box::new(call),
                data_type,
                array: false,
            },
            None => call,
        })
    }

    pub(super) fn json_fallback(&mut self) -> Result<Option<JsonFallback>> {
        Ok(Some(if self.eat_kw(Kw::Null) {
            JsonFallback::Null
        } else if self.eat_kw(Kw::Error) {
            JsonFallback::Error
        } else if self.eat_kw(Kw::Default) {
            JsonFallback::Default(self.parse_expr()?)
        } else {
            return Ok(None);
        }))
    }

    fn against(&mut self, columns: Vec<Expr>) -> Result<MySqlExpr> {
        self.expect_kw(Kw::Against)?;
        self.expect(Tk::LParen)?;
        // `IN` starts the mode here.
        let query = self.subexpr(mysql::COMPARE)?;
        let mut mode = MatchMode::Natural;
        if self.eat_kw(Kw::In) {
            if self.eat_kw(Kw::Boolean) {
                mode = MatchMode::Boolean;
            } else {
                self.expect_kws(&[Kw::Natural, Kw::Language])?;
            }
            self.expect_kw(Kw::Mode)?;
        }
        if mode == MatchMode::Natural && self.eat_kw(Kw::With) {
            self.expect_kws(&[Kw::Query, Kw::Expansion])?;
            mode = MatchMode::Expansion;
        }
        self.expect(Tk::RParen)?;
        Ok(MySqlExpr::Match {
            columns,
            query,
            mode,
        })
    }

    /// The arguments and suffixes of a call of `name`, whose keyword is `kw`
    /// when nothing qualifies it.
    fn call(&mut self, name: ObjectName, kw: Kw) -> Result<Expr> {
        let open = self.at;
        self.expect(Tk::LParen)?;
        let mut function = Function {
            name,
            args: FunctionArguments::None,
            null_treatment: None,
            over: None,
            within_group: Vec::new(),
            keep: None,
        };
        if matches!(self.kw(), Kw::Select | Kw::With) {
            function.args = FunctionArguments::Subquery(Box::new(self.parse_query()?));
        } else {
            let list = self.arguments(kw, open, &mut function.null_treatment)?;
            function.args = FunctionArguments::List(list);
        }
        self.expect(Tk::RParen)?;
        if self.eat_kws(&[Kw::Within, Kw::Group]) {
            self.expect(Tk::LParen)?;
            self.expect_kws(&[Kw::Order, Kw::By])?;
            function.within_group = self.comma_separated(Self::parse_order_by_expr)?;
            self.expect(Tk::RParen)?;
        }
        if self.dialect.is_oracle() && self.is_kw(Kw::Keep) && self.nth(1).kind == Tk::LParen {
            self.at += 2;
            self.expect_kw(Kw::DenseRank)?;
            let last = self.eat_kw(Kw::Last);
            if !last {
                self.expect_kw(Kw::First)?;
            }
            self.expect_kws(&[Kw::Order, Kw::By])?;
            function.keep = Some(Box::new(Keep {
                last,
                order_by: self.comma_separated(Self::parse_order_by_expr)?,
            }));
            self.expect(Tk::RParen)?;
        }
        if function.null_treatment.is_none() {
            function.null_treatment = self.null_treatment();
        }
        if self.is_kw(Kw::Over) && !matches!(self.nth(1).kind, Tk::Comma | Tk::End | Tk::RParen) {
            self.at += 1;
            function.over = Some(self.window()?);
        }
        Ok(Expr::Function(Box::new(function)))
    }

    fn null_treatment(&mut self) -> Option<NullTreatment> {
        if self.eat_kws(&[Kw::Ignore, Kw::Nulls]) {
            Some(NullTreatment::IgnoreNulls)
        } else if self.eat_kws(&[Kw::Respect, Kw::Nulls]) {
            Some(NullTreatment::RespectNulls)
        } else {
            None
        }
    }

    fn arguments(
        &mut self,
        kw: Kw,
        open: usize,
        nulls: &mut Option<NullTreatment>,
    ) -> Result<FunctionArgumentList> {
        let mut list = FunctionArgumentList::default();
        if self.eat_kw(Kw::Distinct) {
            list.duplicate_treatment = Some(DuplicateTreatment::Distinct);
        } else if self.is_kw(Kw::All)
            && !matches!(self.nth(1).kind, Tk::RParen | Tk::Comma | Tk::Period)
        {
            self.at += 1;
            list.duplicate_treatment = Some(DuplicateTreatment::All);
        }
        if self.kind() == Tk::RParen {
            return Ok(list);
        }
        if !self.json_null(&mut list) {
            // Most calls have one or two arguments.
            list.args
                .reserve_exact(if self.after_first_comma() { 2 } else { 1 });
            loop {
                let arg = self.argument(kw)?;
                list.args.push(arg);
                if !self.eat(Tk::Comma) {
                    break;
                }
            }
        }
        if let (Kw::Substr | Kw::Substring, true) = (kw, self.eat_kw(Kw::From)) {
            list.args.push(FunctionArg::Unnamed(self.parse_expr()?));
            if self.eat_kw(Kw::For) {
                list.args.push(FunctionArg::Unnamed(self.parse_expr()?));
            }
        }
        if self.dialect.is_oracle()
            && matches!(kw, Kw::JsonValue | Kw::JsonQuery | Kw::JsonExists)
            && !matches!(self.kind(), Tk::RParen)
            && !self.is_kw(Kw::Passing)
        {
            let clauses = self.json_clauses(open)?;
            list.clauses
                .push(FunctionArgumentClause::Json(Box::new(clauses)));
            return Ok(list);
        }
        if nulls.is_none() {
            *nulls = self.null_treatment();
        }
        self.json_null(&mut list);
        if self.eat_kw(Kw::Returning) {
            let returning = Some(self.parse_data_type()?);
            list.clauses
                .push(FunctionArgumentClause::Json(Box::new(JsonClauses {
                    returning,
                    ..Default::default()
                })));
        }
        if self.eat_kws(&[Kw::Order, Kw::By]) {
            let keys = self.comma_separated(Self::parse_order_by_expr)?;
            list.clauses.push(FunctionArgumentClause::OrderBy(keys));
        }
        if self.dialect.is_mysql() && self.eat_kw(Kw::Separator) {
            let separator = self.parse_value()?;
            list.clauses
                .push(FunctionArgumentClause::Separator(separator));
        }
        if self.eat_kws(&[Kw::On, Kw::Overflow]) {
            let overflow = self.overflow()?;
            list.clauses
                .push(FunctionArgumentClause::OnOverflow(overflow));
        }
        Ok(list)
    }

    /// Whether a comma separates this argument from another one. Looks no
    /// further than the first parenthesis.
    fn after_first_comma(&self) -> bool {
        self.rest()
            .iter()
            .find(|token| matches!(token.kind, Tk::Comma | Tk::LParen | Tk::RParen | Tk::End))
            .is_some_and(|token| token.kind == Tk::Comma)
    }

    /// `NULL ON NULL` and `ABSENT ON NULL`.
    fn json_null(&mut self, list: &mut FunctionArgumentList) -> bool {
        let absent = self.is_kw(Kw::Absent);
        let found =
            (absent || self.is_kw(Kw::Null)) && self.nth(1).is(Kw::On) && self.nth(2).is(Kw::Null);
        if found {
            self.at += 3;
            list.clauses
                .push(FunctionArgumentClause::JsonNull { absent });
        }
        found
    }

    fn overflow(&mut self) -> Result<ListAggOnOverflow> {
        if self.eat_kw(Kw::Error) {
            return Ok(ListAggOnOverflow::Error);
        }
        self.expect_kw(Kw::Truncate)?;
        let filler = if matches!(self.kw(), Kw::With | Kw::Without) || self.kind() == Tk::RParen {
            None
        } else {
            Some(self.parse_expr()?)
        };
        let with_count = if self.eat_kws(&[Kw::Without, Kw::Count]) {
            false
        } else if self.eat_kws(&[Kw::With, Kw::Count]) {
            true
        } else {
            return Err(self.expected("WITH COUNT or WITHOUT COUNT"));
        };
        Ok(ListAggOnOverflow::Truncate { filler, with_count })
    }

    fn argument(&mut self, kw: Kw) -> Result<FunctionArg> {
        if self.eat(Tk::Star) {
            return Ok(FunctionArg::Wildcard);
        }
        if let Some(name) = self.qualified_wildcard()? {
            return Ok(FunctionArg::QualifiedWildcard(name));
        }
        // `KEY` before a member's name says nothing more.
        if kw == Kw::JsonObject
            && self.is_kw(Kw::Key)
            && !matches!(
                self.nth(1).kind,
                Tk::Comma | Tk::RParen | Tk::Period | Tk::Colon | Tk::LParen
            )
            && !self.nth(1).is(Kw::Value)
        {
            self.at += 1;
        }
        let expr = self.parse_expr()?;
        let operator = if self.dialect.is_mysql() {
            return Ok(FunctionArg::Unnamed(expr));
        } else if self.eat(Tk::FatArrow) {
            FunctionArgOperator::RightArrow
        } else if self.eat(Tk::Colon) {
            FunctionArgOperator::Colon
        } else if self.eat_kw(Kw::Value) {
            FunctionArgOperator::Value
        } else {
            return Ok(FunctionArg::Unnamed(expr));
        };
        Ok(FunctionArg::Named {
            name: expr,
            arg: self.parse_expr()?,
            operator,
        })
    }

    /// `name.*` or `schema.name.*`, if that is what follows.
    pub(super) fn qualified_wildcard(&mut self) -> Result<Option<ObjectName>> {
        let mut ahead = 0;
        while matches!(self.nth(ahead).kind, Tk::Word | Tk::QuotedName)
            && self.nth(ahead + 1).kind == Tk::Period
        {
            ahead += 2;
        }
        if ahead == 0 || self.nth(ahead).kind != Tk::Star {
            return Ok(None);
        }
        let mut parts = smallvec::SmallVec::new();
        for _ in 0..ahead / 2 {
            parts.push(self.parse_ident()?);
            self.at += 1;
        }
        self.at += 1;
        Ok(Some(ObjectName(parts)))
    }

    /// The clauses after the path of `JSON_VALUE`, `JSON_QUERY` and
    /// `JSON_EXISTS`, up to the parenthesis that closes the one at `open`.
    fn json_clauses(&mut self, open: usize) -> Result<JsonClauses> {
        let first = self.at;
        let unknown = |parser: &Self| {
            let after = open + parser.after_group_at(open);
            let end = parser.tokens[after.saturating_sub(2).max(first)].end;
            let text = &parser.sql[parser.tokens[first].start as usize..end as usize];
            DbError::Syntax(format!("unrecognized JSON clause `{text}`"))
        };
        let mut clauses = JsonClauses::default();
        while self.kind() != Tk::RParen {
            if self.eat_kw(Kw::Returning) {
                if self.kind() == Tk::RParen {
                    return Err(unknown(self));
                }
                clauses.returning = Some(self.parse_data_type()?);
                let _ = self.eat_kw(Kw::Truncate);
                continue;
            }
            if let kw @ (Kw::With | Kw::Without) = self.kw() {
                self.at += 1;
                let mut wrapper = if kw == Kw::With {
                    JsonWrapper::Unconditional
                } else {
                    JsonWrapper::Without
                };
                if self.eat_kw(Kw::Conditional) {
                    wrapper = JsonWrapper::Conditional;
                } else {
                    let _ = self.eat_kw(Kw::Unconditional);
                }
                let _ = self.eat_kw(Kw::Array);
                if !self.eat_kw(Kw::Wrapper) {
                    return Err(unknown(self));
                }
                clauses.wrapper = Some(wrapper);
                continue;
            }
            let kw = self.kw();
            self.advance();
            let response = match kw {
                Kw::Error => JsonResponse::Error,
                Kw::Null => JsonResponse::Null,
                Kw::True => JsonResponse::True,
                Kw::False => JsonResponse::False,
                Kw::Empty if self.eat_kw(Kw::Object) => JsonResponse::EmptyObject,
                Kw::Empty => {
                    let _ = self.eat_kw(Kw::Array);
                    JsonResponse::EmptyArray
                }
                Kw::Default => JsonResponse::Default(self.parse_expr()?),
                _ => return Err(unknown(self)),
            };
            if !self.eat_kw(Kw::On) {
                return Err(unknown(self));
            }
            let when = self.kw();
            self.advance();
            match when {
                Kw::Error => clauses.on_error = Some(response),
                Kw::Empty => clauses.on_empty = Some(response),
                Kw::Mismatch => {}
                _ => return Err(unknown(self)),
            }
        }
        Ok(clauses)
    }

    fn after_group_at(&self, open: usize) -> usize {
        let mut depth = 0usize;
        for (index, token) in self.tokens[open..].iter().enumerate() {
            match token.kind {
                Tk::LParen => depth += 1,
                Tk::RParen => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return index + 1;
                    }
                }
                _ => {}
            }
        }
        self.tokens.len() - open
    }

    /// What follows `OVER`: a specification or the name of one.
    pub(super) fn window(&mut self) -> Result<WindowType> {
        if self.kind() != Tk::LParen {
            return Ok(WindowType::NamedWindow(self.parse_ident()?));
        }
        self.at += 1;
        let mut spec = WindowSpec::default();
        if self.names()
            && !matches!(
                self.kw(),
                Kw::Partition | Kw::Order | Kw::Rows | Kw::Range | Kw::Groups
            )
        {
            spec.window_name = Some(self.parse_ident()?);
        }
        if self.eat_kws(&[Kw::Partition, Kw::By]) {
            spec.partition_by = self.comma_separated(Self::parse_expr)?;
        }
        if self.eat_kws(&[Kw::Order, Kw::By]) {
            spec.order_by = self.comma_separated(Self::parse_order_by_expr)?;
        }
        let units = match self.kw() {
            Kw::Rows => Some(WindowFrameUnits::Rows),
            Kw::Range => Some(WindowFrameUnits::Range),
            Kw::Groups => Some(WindowFrameUnits::Groups),
            _ => None,
        };
        if let Some(units) = units {
            self.at += 1;
            let (start_bound, end_bound) = if self.eat_kw(Kw::Between) {
                let start = self.frame_bound()?;
                self.expect_kw(Kw::And)?;
                (start, Some(self.frame_bound()?))
            } else {
                (self.frame_bound()?, None)
            };
            spec.window_frame = Some(WindowFrame {
                units,
                start_bound,
                end_bound,
            });
        }
        self.expect(Tk::RParen)?;
        Ok(WindowType::WindowSpec(spec))
    }

    fn frame_bound(&mut self) -> Result<WindowFrameBound> {
        if self.eat_kws(&[Kw::Current, Kw::Row]) {
            return Ok(WindowFrameBound::CurrentRow);
        }
        let distance = if self.eat_kw(Kw::Unbounded) {
            None
        } else {
            // `AND` separates the bounds.
            Some(self.boxed(mysql::AND)?)
        };
        if self.eat_kw(Kw::Preceding) {
            Ok(WindowFrameBound::Preceding(distance))
        } else if self.eat_kw(Kw::Following) {
            Ok(WindowFrameBound::Following(distance))
        } else {
            Err(self.expected("PRECEDING or FOLLOWING"))
        }
    }

    pub fn parse_order_by_expr(&mut self) -> Result<OrderByExpr> {
        Ok(OrderByExpr {
            expr: self.parse_expr()?,
            options: self.order_by_options()?,
        })
    }

    pub(super) fn order_by_options(&mut self) -> Result<OrderByOptions> {
        let asc = if self.eat_kw(Kw::Asc) {
            Some(true)
        } else if self.eat_kw(Kw::Desc) {
            Some(false)
        } else {
            None
        };
        let nulls_first = if self.eat_kw(Kw::Nulls) {
            let first = self.eat_kw(Kw::First);
            if !first {
                self.expect_kw(Kw::Last)?;
            }
            Some(first)
        } else {
            None
        };
        Ok(OrderByOptions { asc, nulls_first })
    }

    /// Parse the whole text as one expression.
    pub fn parse_only_expr(&mut self) -> Result<Expr> {
        let expr = self.parse_expr()?;
        if self.at_end() {
            return Ok(expr);
        }
        Err(syntax_at(
            self.sql,
            self.peek().start as usize,
            "expression must be a single scalar expression",
        ))
    }
}

/// Units of MySQL that name more than one field.
const MYSQL_UNITS: [&str; 11] = [
    "SECOND_MICROSECOND",
    "MINUTE_MICROSECOND",
    "MINUTE_SECOND",
    "HOUR_MICROSECOND",
    "HOUR_SECOND",
    "HOUR_MINUTE",
    "DAY_MICROSECOND",
    "DAY_SECOND",
    "DAY_MINUTE",
    "DAY_HOUR",
    "YEAR_MONTH",
];

impl Parser<'_> {
    /// An expression without operators that bind looser than a sign.
    pub(super) fn operand(&mut self) -> Result<Expr> {
        self.subexpr(mysql::COLLATE)
    }
}

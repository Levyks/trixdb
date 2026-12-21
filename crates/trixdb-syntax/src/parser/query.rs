//! Queries and the tables they read.

use smol_str::SmolStr;
use trixdb_core::{DbError, Rule};

use super::{Parser, Result, balance, too_deep};
use crate::ast::*;
use crate::keyword::Kw;
use crate::lexer::{Tk, Token, syntax_at};

/// Levels a set operation adds: it compiles both a query and the operation.
const SET_OPERATION: usize = 2;

/// Words that go on with a statement after a select item, so that they are no
/// alias without `AS`.
fn ends_item(kw: Kw) -> bool {
    matches!(
        kw,
        Kw::With
            | Kw::Explain
            | Kw::Analyze
            | Kw::Select
            | Kw::Where
            | Kw::Group
            | Kw::Sort
            | Kw::Having
            | Kw::Order
            | Kw::Lateral
            | Kw::View
            | Kw::Limit
            | Kw::Offset
            | Kw::Fetch
            | Kw::Union
            | Kw::Except
            | Kw::Exclude
            | Kw::Intersect
            | Kw::Minus
            | Kw::Cluster
            | Kw::Distribute
            | Kw::Returning
            | Kw::Values
            | Kw::From
            | Kw::Into
            | Kw::End
            | Kw::For
            | Kw::As
    )
}

/// The same after a table.
fn ends_table(kw: Kw) -> bool {
    match kw {
        Kw::Exclude | Kw::Into | Kw::Values => false,
        Kw::Pivot
        | Kw::Unpivot
        | Kw::On
        | Kw::Join
        | Kw::Inner
        | Kw::Cross
        | Kw::Full
        | Kw::Left
        | Kw::Right
        | Kw::Natural
        | Kw::Using
        | Kw::Outer
        | Kw::Set
        | Kw::Qualify
        | Kw::Window
        | Kw::Partition
        | Kw::Start
        | Kw::Connect
        | Kw::When => true,
        _ => ends_item(kw),
    }
}

impl Parser<'_> {
    pub fn parse_query(&mut self) -> Result<Query> {
        self.nested(|parser| {
            let outer = std::mem::take(&mut parser.height);
            let query = parser.query()?;
            parser.rise(parser.height + 1)?;
            parser.height = parser.height.max(outer);
            Ok(query)
        })
    }

    fn query(&mut self) -> Result<Query> {
        let with = if self.eat_kw(Kw::With) {
            Some(With {
                recursive: self.eat_kw(Kw::Recursive),
                cte_tables: self.comma_separated(Self::cte)?,
            })
        } else {
            None
        };
        let mut query = Query {
            with,
            ..Query::from(self.set_expr(0)?)
        };
        if self.is_kw(Kw::Order) {
            self.at += 1;
            let siblings = self.dialect.is_oracle() && self.eat_kw(Kw::Siblings);
            self.expect_kw(Kw::By)?;
            // `ORDER BY ALL` orders by every item.
            let all = self.is_kw(Kw::All)
                && (matches!(self.nth(1).kind, Tk::End | Tk::RParen | Tk::Semicolon)
                    || matches!(
                        self.nth(1).kw,
                        Kw::Asc | Kw::Desc | Kw::Nulls | Kw::Limit | Kw::Offset | Kw::Fetch
                    ));
            let kind = if all {
                self.at += 1;
                OrderByKind::All(self.order_by_options()?)
            } else {
                OrderByKind::Expressions(self.comma_separated(Self::parse_order_by_expr)?)
            };
            query.order_by = Some(OrderBy { kind, siblings });
        }
        self.limits(&mut query)?;
        while self.is_kw(Kw::For) && matches!(self.nth(1).kw, Kw::Update | Kw::Share) {
            self.at += 1;
            let lock = self.lock()?;
            query.locks.push(lock);
        }
        Ok(query)
    }

    fn cte(&mut self) -> Result<Cte> {
        let alias = TableAlias {
            name: self.parse_ident()?,
            columns: self.optional_names()?,
        };
        self.expect_kw(Kw::As)?;
        self.expect(Tk::LParen)?;
        let query = Box::new(self.parse_query()?);
        self.expect(Tk::RParen)?;
        Ok(Cte { alias, query })
    }

    /// `LIMIT`, `OFFSET` and `FETCH`, in either vendor's order.
    fn limits(&mut self, query: &mut Query) -> Result<()> {
        let (mut limit, mut offset) = (None, None);
        loop {
            if limit.is_none() && self.eat_kw(Kw::Limit) {
                let first = self.parse_expr()?;
                if self.dialect.is_mysql() && offset.is_none() && self.eat(Tk::Comma) {
                    query.limit_clause = Some(LimitClause::OffsetCommaLimit {
                        offset: first,
                        limit: self.parse_expr()?,
                    });
                    return Ok(());
                }
                limit = Some(first);
            } else if offset.is_none() && self.eat_kw(Kw::Offset) {
                offset = Some(self.parse_expr()?);
                let _ = self.eat_kw(Kw::Rows) || self.eat_kw(Kw::Row);
            } else {
                break;
            }
        }
        if limit.is_some() || offset.is_some() {
            query.limit_clause = Some(LimitClause::LimitOffset { limit, offset });
        }
        if self.eat_kw(Kw::Fetch) {
            query.fetch = Some(self.fetch()?);
        }
        Ok(())
    }

    fn fetch(&mut self) -> Result<Fetch> {
        if !self.eat_kw(Kw::First) {
            self.expect_kw(Kw::Next)?;
        }
        let (mut quantity, mut percent) = (None, false);
        if !matches!(self.kw(), Kw::Row | Kw::Rows) {
            quantity = Some(self.parse_expr()?);
            percent = self.eat_kw(Kw::Percent);
        }
        if !self.eat_kw(Kw::Rows) {
            self.expect_kw(Kw::Row)?;
        }
        let with_ties = self.eat_kws(&[Kw::With, Kw::Ties]);
        if !with_ties {
            self.expect_kw(Kw::Only)?;
        }
        Ok(Fetch {
            with_ties,
            percent,
            quantity,
        })
    }

    /// A locking clause, after `FOR`.
    fn lock(&mut self) -> Result<LockClause> {
        let share = self.eat_kw(Kw::Share);
        if !share {
            self.expect_kw(Kw::Update)?;
        }
        let of = if self.eat_kw(Kw::Of) {
            self.comma_separated(Self::parse_object_name)?
        } else {
            Vec::new()
        };
        let wait = if self.eat_kw(Kw::Nowait) {
            LockWait::Nowait
        } else if self.eat_kw(Kw::Skip) {
            self.expect_kw(Kw::Locked)?;
            LockWait::SkipLocked
        } else if self.dialect.is_oracle() && self.eat_kw(Kw::Wait) {
            LockWait::Seconds(self.wait_seconds()?)
        } else {
            LockWait::Default
        };
        Ok(LockClause { share, of, wait })
    }

    /// The seconds after `WAIT`.
    pub fn wait_seconds(&mut self) -> Result<u64> {
        let token = self.advance();
        let what = match token.kind {
            Tk::Number => match self.text(token).parse() {
                Ok(seconds) => return Ok(seconds),
                Err(_) => format!("invalid WAIT seconds `{}`", self.text(token)),
            },
            Tk::End => "expected wait seconds after WAIT".into(),
            _ => "expected numeric seconds after WAIT".into(),
        };
        Err(DbError::Syntax(what))
    }

    /// The set operator `token` is, and how tight it binds. Oracle runs them
    /// in the order they are written; in MySQL `INTERSECT` goes first.
    pub(super) fn set_operator(&self, token: Token) -> Option<(SetOperator, u8)> {
        let mysql = self.dialect.is_mysql();
        match token.kw {
            Kw::Union => Some((SetOperator::Union, 1)),
            Kw::Except => Some((SetOperator::Except, 1)),
            Kw::Minus if !mysql => Some((SetOperator::Except, 1)),
            Kw::Intersect => Some((SetOperator::Intersect, if mysql { 2 } else { 1 })),
            _ => None,
        }
    }

    fn set_expr(&mut self, min: u8) -> Result<SetExpr> {
        let mut left = self.set_operand()?;
        while let Some((op, level)) = self.set_operator(self.peek()).filter(|(_, l)| *l > min) {
            let first = std::mem::take(&mut self.height);
            let all = self.set_quantifier();
            let right = self.set_expr(level)?;
            let height = std::mem::take(&mut self.height);
            let join = |left, right| SetExpr::SetOperation {
                left: Box::new(left),
                op,
                all,
                right: Box::new(right),
            };
            // Both kinds of `UNION` are associative.
            let mut operands = Vec::new();
            let mut pair = Some(((left, first), (right, height)));
            while op == SetOperator::Union && self.same_union(all) {
                operands.extend(pair.take().map(<[_; 2]>::from).into_iter().flatten());
                self.set_quantifier();
                let operand = self.set_expr(level)?;
                operands.push((operand, std::mem::take(&mut self.height)));
            }
            let height;
            (left, height) = match pair {
                Some(((left, lh), (right, rh))) => (join(left, right), lh.max(rh) + SET_OPERATION),
                None => balance(operands, SET_OPERATION, join),
            };
            self.rise(height)?;
        }
        Ok(left)
    }

    /// Take a set operator and its quantifier: whether duplicates stay.
    fn set_quantifier(&mut self) -> bool {
        self.at += 1;
        let all = self.eat_kw(Kw::All);
        let _ = !all && self.eat_kw(Kw::Distinct);
        all
    }

    fn same_union(&self, all: bool) -> bool {
        self.is_kw(Kw::Union) && self.nth(1).is(Kw::All) == all
    }

    fn set_operand(&mut self) -> Result<SetExpr> {
        let token = self.peek();
        match token.kw {
            Kw::Select => {
                self.at += 1;
                Ok(SetExpr::Select(Box::new(self.select()?)))
            }
            Kw::Values => {
                self.at += 1;
                self.values().map(SetExpr::Values)
            }
            Kw::Value if self.dialect.is_mysql() => {
                self.at += 1;
                self.values().map(SetExpr::Values)
            }
            Kw::Table if self.dialect.is_mysql() => {
                self.at += 1;
                self.parse_object_name().map(SetExpr::Table)
            }
            _ if token.kind == Tk::LParen => {
                self.at += 1;
                let query = self.parse_query()?;
                self.expect(Tk::RParen)?;
                Ok(SetExpr::Query(Box::new(query)))
            }
            _ => Err(self.expected("SELECT, VALUES, or a subquery in the query body")),
        }
    }

    fn values(&mut self) -> Result<Values> {
        let mut explicit_row = false;
        let rows = self.comma_separated(|parser| {
            explicit_row |= parser.eat_kw(Kw::Row);
            parser.expect(Tk::LParen)?;
            let mut row = Vec::new();
            if parser.kind() != Tk::RParen {
                row = parser.comma_separated(Self::parse_expr)?;
            }
            parser.expect(Tk::RParen)?;
            Ok(row)
        })?;
        Ok(Values { explicit_row, rows })
    }

    /// A select, after its keyword.
    fn select(&mut self) -> Result<Select> {
        let mut select = Select::default();
        loop {
            match self.kw() {
                Kw::Distinct => select.distinct = true,
                Kw::Distinctrow if self.dialect.is_mysql() => select.distinct = true,
                Kw::Unique if self.dialect.is_oracle() => select.distinct = true,
                Kw::All => {}
                Kw::HighPriority | Kw::StraightJoin | Kw::SqlNoCache if self.dialect.is_mysql() => {
                }
                Kw::None if self.dialect.is_mysql() && self.is_modifier() => {}
                _ => break,
            }
            self.at += 1;
        }
        select.projection = self.comma_separated(Self::parse_select_item)?;
        if self.eat_kw(Kw::Into) {
            select.into = Some(self.parse_object_name()?);
        }
        if self.eat_kw(Kw::From) {
            select.from = self.comma_separated(Self::parse_table_with_joins)?;
        }
        if self.eat_kw(Kw::Where) {
            select.selection = Some(self.parse_expr()?);
        }
        while self.is_kw(Kw::Connect) || self.is_kw(Kw::Start) && self.nth(1).is(Kw::With) {
            let step = self.connect_by()?;
            select.connect_by.push(step);
        }
        if self.eat_kws(&[Kw::Group, Kw::By]) {
            select.group_by = self.group_by()?;
        }
        if self.eat_kw(Kw::Having) {
            select.having = Some(self.parse_expr()?);
        }
        if self.eat_kw(Kw::Window) {
            select.named_window = self.comma_separated(|parser| {
                let name = parser.parse_ident()?;
                parser.expect_kw(Kw::As)?;
                Ok(NamedWindowDefinition {
                    name,
                    window: parser.window()?,
                })
            })?;
        }
        if self.eat_kw(Kw::Qualify) {
            select.qualify = Some(self.parse_expr()?);
        }
        // Each join becomes a level of the plan.
        let joins: usize = select.from.iter().map(|table| table.joins.len()).sum();
        self.rise(self.height + joins + select.from.len().saturating_sub(1))?;
        Ok(select)
    }

    /// The hints of MySQL that change nothing here.
    fn is_modifier(&self) -> bool {
        [
            "SQL_SMALL_RESULT",
            "SQL_BIG_RESULT",
            "SQL_BUFFER_RESULT",
            "SQL_CALC_FOUND_ROWS",
        ]
        .iter()
        .any(|word| self.is_word(word))
    }

    pub fn parse_select_item(&mut self) -> Result<SelectItem> {
        if self.eat(Tk::Star) {
            return Ok(SelectItem::Wildcard);
        }
        if let Some(name) = self.qualified_wildcard()? {
            return Ok(SelectItem::QualifiedWildcard(name));
        }
        let first = self.at;
        let expr = self.parse_expr()?;
        let mut text = self.span_from(first);
        if self.dialect.is_oracle() {
            // Oracle heads the column with everything up to the next token,
            // a comment included.
            text.end = self.peek().start;
        }
        Ok(match self.item_alias()? {
            Some(alias) => SelectItem::ExprWithAlias { expr, alias },
            None => SelectItem::UnnamedExpr {
                expr,
                text: SmolStr::new(text.text(self.sql).trim_end()),
            },
        })
    }

    fn item_alias(&mut self) -> Result<Option<Ident>> {
        if self.eat_kw(Kw::As) {
            return self.alias_name().map(Some);
        }
        let token = self.peek();
        let named = match token.kind {
            Tk::Word => !ends_item(token.kw),
            Tk::QuotedName | Tk::String => true,
            _ => false,
        };
        if named {
            self.alias_name().map(Some)
        } else {
            Ok(None)
        }
    }

    /// An alias, which may be written as a string.
    fn alias_name(&mut self) -> Result<Ident> {
        let token = self.peek();
        if token.kind != Tk::String {
            return self.parse_ident();
        }
        let quote = char::from(self.text(token).as_bytes()[0]);
        Ok(Ident::with_quote(quote, self.parse_string()?))
    }

    /// `expr [[AS] alias]`
    fn expr_with_alias(&mut self) -> Result<ExprWithAlias> {
        Ok(ExprWithAlias {
            expr: self.parse_expr()?,
            alias: self.item_alias()?,
        })
    }

    fn connect_by(&mut self) -> Result<ConnectByKind> {
        if self.eat_kws(&[Kw::Start, Kw::With]) {
            return Ok(ConnectByKind::StartWith(Box::new(self.parse_expr()?)));
        }
        self.expect_kws(&[Kw::Connect, Kw::By])?;
        let nocycle = self.eat_kw(Kw::Nocycle);
        let outer = std::mem::replace(&mut self.connect_by, true);
        let relationships = self.comma_separated(Self::parse_expr);
        self.connect_by = outer;
        Ok(ConnectByKind::ConnectBy {
            nocycle,
            relationships: relationships?,
        })
    }

    fn group_by(&mut self) -> Result<GroupByExpr> {
        let all = self.is_kw(Kw::All) && self.nth(1).kind != Tk::Period;
        let keys = if all {
            self.at += 1;
            Vec::new()
        } else {
            self.comma_separated(Self::group_key)?
        };
        let mut modifiers = Vec::new();
        while self.is_kw(Kw::With) {
            modifiers.push(match self.nth(1).kw {
                Kw::Rollup => GroupByWithModifier::Rollup,
                Kw::Cube => GroupByWithModifier::Cube,
                _ => break,
            });
            self.at += 2;
        }
        Ok(if all {
            GroupByExpr::All(modifiers)
        } else {
            GroupByExpr::Expressions(keys, modifiers)
        })
    }

    fn group_key(&mut self) -> Result<Expr> {
        let call = self.nth(1).kind == Tk::LParen;
        if call && self.eat_kw(Kw::Rollup) {
            return self.parenthesized(Self::grouping_set).map(Expr::Rollup);
        }
        if call && self.eat_kw(Kw::Cube) {
            return self.parenthesized(Self::grouping_set).map(Expr::Cube);
        }
        if self.nth(2).kind == Tk::LParen && self.eat_kws(&[Kw::Grouping, Kw::Sets]) {
            return self
                .parenthesized(Self::grouping_set)
                .map(Expr::GroupingSets);
        }
        if self.kind() == Tk::LParen && self.nth(1).kind == Tk::RParen {
            self.at += 2;
            return Ok(Expr::Tuple(Vec::new()));
        }
        self.parse_expr()
    }

    /// One expression, or the ones between parentheses.
    fn grouping_set(&mut self) -> Result<Vec<Expr>> {
        if self.kind() == Tk::LParen && self.nth(1).kind == Tk::RParen {
            self.at += 2;
            return Ok(Vec::new());
        }
        Ok(match self.parse_expr()? {
            Expr::Nested(expr) => vec![*expr],
            Expr::Tuple(items) => items,
            expr => vec![expr],
        })
    }

    pub fn parse_table_with_joins(&mut self) -> Result<TableWithJoins> {
        let relation = self.parse_table_factor()?;
        let mut joins = Vec::new();
        while let Some(join) = self.join()? {
            joins.push(join);
        }
        Ok(TableWithJoins { relation, joins })
    }

    fn join(&mut self) -> Result<Option<Join>> {
        use JoinOperator::*;
        if self.eat_kw(Kw::Cross) {
            if self.eat_kw(Kw::Apply) {
                return Ok(Some(Join {
                    relation: self.parse_table_factor()?,
                    join_operator: CrossApply,
                }));
            }
            self.expect_kw(Kw::Join)?;
            let relation = self.parse_table_factor()?;
            // MySQL's `CROSS JOIN` is another word for `JOIN`.
            let on = if self.dialect.is_mysql() {
                self.join_constraint(false)?
            } else {
                JoinConstraint::None
            };
            return Ok(Some(Join {
                relation,
                join_operator: CrossJoin(on),
            }));
        }
        if self.eat_kws(&[Kw::Outer, Kw::Apply]) {
            return Ok(Some(Join {
                relation: self.parse_table_factor()?,
                join_operator: OuterApply,
            }));
        }
        let natural = self.eat_kw(Kw::Natural);
        let kw = self.kw();
        let operator: fn(JoinConstraint) -> JoinOperator = match kw {
            Kw::Join => Inner,
            Kw::Inner => {
                self.at += 1;
                Inner
            }
            Kw::Left | Kw::Right | Kw::Full => {
                self.at += 1;
                let _ = self.eat_kw(Kw::Outer);
                match kw {
                    Kw::Left => LeftOuter,
                    Kw::Right => RightOuter,
                    _ => FullOuter,
                }
            }
            Kw::StraightJoin if self.dialect.is_mysql() => StraightJoin,
            _ if natural => return Err(self.expected("a join type after NATURAL")),
            _ => return Ok(None),
        };
        if kw == Kw::StraightJoin {
            self.at += 1;
        } else {
            self.expect_kw(Kw::Join)?;
        }
        let relation = self.parse_table_factor()?;
        Ok(Some(Join {
            relation,
            join_operator: operator(self.join_constraint(natural)?),
        }))
    }

    fn join_constraint(&mut self, natural: bool) -> Result<JoinConstraint> {
        Ok(if natural {
            JoinConstraint::Natural
        } else if self.eat_kw(Kw::On) {
            JoinConstraint::On(self.parse_expr()?)
        } else if self.eat_kw(Kw::Using) {
            JoinConstraint::Using(self.parenthesized(Self::parse_object_name)?)
        } else {
            JoinConstraint::None
        })
    }

    pub fn parse_table_factor(&mut self) -> Result<TableFactor> {
        let mut table = self.nested(Self::table_factor)?;
        // Each stands around the table before it.
        let mut around = 0;
        while matches!(self.kw(), Kw::Pivot | Kw::Unpivot) && self.dialect.is_oracle() {
            around += 1;
            if around > super::MAX_DEPTH {
                return Err(too_deep());
            }
            table = if self.advance().is(Kw::Pivot) {
                self.pivot(table)?
            } else {
                self.unpivot(table)?
            };
        }
        Ok(table)
    }

    fn table_factor(&mut self) -> Result<TableFactor> {
        let token = self.peek();
        let call = self.nth(1).kind == Tk::LParen;
        if self.eat_kw(Kw::Lateral) {
            if self.kind() == Tk::LParen {
                self.at += 1;
                return self.derived(true);
            }
            let expr = self.parse_expr()?;
            return Ok(TableFactor::TableFunction {
                lateral: true,
                expr,
                alias: self.table_alias()?,
            });
        }
        if token.kind == Tk::LParen {
            return self.table_group();
        }
        if call && self.eat_kw(Kw::Table) {
            self.at += 1;
            let expr = self.parse_expr()?;
            self.expect(Tk::RParen)?;
            return Ok(TableFactor::TableFunction {
                lateral: false,
                expr,
                alias: self.table_alias()?,
            });
        }
        if call && self.eat_kw(Kw::JsonTable) {
            return self.json_table();
        }
        if call && self.eat_kw(Kw::Xmltable) {
            return self.xml_table();
        }
        if ends_table(token.kw) {
            return Err(self.expected("a table"));
        }
        let name = self.parse_object_name()?;
        let mut args = None;
        let mut partitions = Vec::new();
        if self.is_kw(Kw::Partition) && self.nth(1).kind == Tk::LParen {
            self.at += 1;
            partitions = self.parse_names()?;
        } else if self.kind() == Tk::LParen {
            self.at += 1;
            let mut list = Vec::new();
            if self.kind() != Tk::RParen {
                list = self.comma_separated(|parser| {
                    let name = parser.parse_expr()?;
                    if !parser.eat(Tk::FatArrow) {
                        return Ok(FunctionArg::Unnamed(name));
                    }
                    Ok(FunctionArg::Named {
                        name,
                        arg: parser.parse_expr()?,
                        operator: FunctionArgOperator::RightArrow,
                    })
                })?;
            }
            self.expect(Tk::RParen)?;
            args = Some(list);
        }
        self.sample_clause()?;
        let alias = self.table_alias()?;
        let mut index_hints = Vec::new();
        while self.dialect.is_mysql()
            && let Some(hint) = self.index_hint()?
        {
            index_hints.push(hint);
            let _ = self.eat(Tk::Comma);
        }
        Ok(TableFactor::Table {
            name,
            alias,
            args,
            partitions,
            index_hints,
        })
    }

    /// Oracle's `SAMPLE [BLOCK] (percent [, blocks]) [SEED (n)]`. It is checked
    /// and dropped: a scan reads every row.
    fn sample_clause(&mut self) -> Result<()> {
        let block = self.nth(1).is_word(self.sql, "BLOCK");
        let open = if block { 2 } else { 1 };
        if !self.dialect.is_oracle()
            || !self.is_word("SAMPLE")
            || self.nth(open).kind != Tk::LParen
        {
            return Ok(());
        }
        self.at += open + 1;
        self.comma_separated(|parser| parser.expect(Tk::Number))?;
        self.expect(Tk::RParen)?;
        if self.eat_word("SEED") {
            self.expect(Tk::LParen)?;
            self.expect(Tk::Number)?;
            self.expect(Tk::RParen)?;
        }
        Ok(())
    }

    fn index_hint(&mut self) -> Result<Option<IndexHint>> {
        let kind = match self.kw() {
            Kw::Use => IndexHintKind::Use,
            Kw::Ignore => IndexHintKind::Ignore,
            Kw::Force => IndexHintKind::Force,
            _ => return Ok(None),
        };
        if !matches!(self.nth(1).kw, Kw::Index | Kw::Key) {
            return Ok(None);
        }
        self.at += 2;
        if self.eat_kw(Kw::For) {
            let _ = self.eat_kw(Kw::Join)
                || self.eat_kws(&[Kw::Order, Kw::By])
                || self.eat_kws(&[Kw::Group, Kw::By]);
        }
        self.expect(Tk::LParen)?;
        let mut indexes = Vec::new();
        if self.kind() != Tk::RParen {
            indexes = self.comma_separated(Self::parse_ident)?;
        }
        self.expect(Tk::RParen)?;
        Ok(Some(IndexHint { kind, indexes }))
    }

    /// `[AS] name [(column, ...)]`
    pub(super) fn table_alias(&mut self) -> Result<Option<TableAlias>> {
        let token = self.peek();
        let explicit = self.eat_kw(Kw::As);
        let hint = self.dialect.is_mysql()
            && matches!(
                token.kw,
                Kw::Use | Kw::Ignore | Kw::Force | Kw::StraightJoin
            );
        let named = match token.kind {
            Tk::Word => !ends_table(token.kw) && !hint,
            Tk::QuotedName => true,
            _ => false,
        };
        if !explicit && !named {
            return Ok(None);
        }
        Ok(Some(TableAlias {
            name: self.parse_ident()?,
            columns: self.optional_names()?,
        }))
    }

    /// A subquery and its alias, after the opening parenthesis.
    fn derived(&mut self, lateral: bool) -> Result<TableFactor> {
        let subquery = Box::new(self.parse_query()?);
        self.expect(Tk::RParen)?;
        let alias = self.table_alias()?;
        if alias.is_none() && self.dialect.is_mysql() {
            return Err(DbError::Rule(Rule::DerivedTableWithoutAlias));
        }
        Ok(TableFactor::Derived {
            lateral,
            subquery,
            alias,
        })
    }

    /// What a parenthesis holds in a `FROM` clause: a query, or tables.
    fn table_group(&mut self) -> Result<TableFactor> {
        self.at += 1;
        if self.holds_query() {
            return self.derived(false);
        }
        let outer = std::mem::take(&mut self.height);
        let tables = self.parse_table_with_joins()?;
        self.rise(self.height + tables.joins.len())?;
        self.height = self.height.max(outer);
        self.expect(Tk::RParen)?;
        let alias = self.table_alias()?;
        if !tables.joins.is_empty() || matches!(tables.relation, TableFactor::NestedJoin { .. }) {
            return Ok(TableFactor::NestedJoin {
                table_with_joins: Box::new(tables),
                alias,
            });
        }
        // Parentheses around one table mean nothing, but may name it.
        let mut relation = tables.relation;
        if let Some(outer) = alias {
            let slot = match &mut relation {
                TableFactor::Table { alias, .. }
                | TableFactor::Derived { alias, .. }
                | TableFactor::TableFunction { alias, .. }
                | TableFactor::NestedJoin { alias, .. } => alias,
                TableFactor::Pivot(table) => &mut table.alias,
                TableFactor::Unpivot(table) => &mut table.alias,
                TableFactor::JsonTable(table) => &mut table.alias,
                TableFactor::XmlTable(table) => &mut table.alias,
            };
            if let Some(inner) = slot {
                return Err(DbError::Syntax(format!("duplicate alias {}", inner.name)));
            }
            *slot = Some(outer);
        }
        Ok(relation)
    }

    /// Whether the parenthesis just opened holds a query. One in more
    /// parentheses may be the first table of a join instead.
    fn holds_query(&self) -> bool {
        let token = self.peek();
        if matches!(token.kw, Kw::Select | Kw::With | Kw::Values) {
            return true;
        }
        if token.kind != Tk::LParen {
            return token.is(Kw::Table) && self.dialect.is_mysql() && self.nth(1).kind == Tk::Word;
        }
        let mut inner = 1;
        while self.nth(inner).kind == Tk::LParen {
            inner += 1;
        }
        let after = self.nth(self.after_group(0));
        matches!(self.nth(inner).kw, Kw::Select | Kw::With | Kw::Values)
            && (after.kind == Tk::RParen
                || matches!(
                    after.kw,
                    Kw::Order | Kw::Limit | Kw::Offset | Kw::Fetch | Kw::For
                )
                || self.set_operator(after).is_some())
    }

    fn json_table(&mut self) -> Result<TableFactor> {
        self.expect(Tk::LParen)?;
        let json_expr = self.parse_expr()?;
        self.expect(Tk::Comma)?;
        let json_path = self.parse_value()?;
        self.expect_kw(Kw::Columns)?;
        let columns = self.parenthesized(Self::json_table_column)?;
        self.expect(Tk::RParen)?;
        Ok(TableFactor::JsonTable(Box::new(JsonTable {
            json_expr,
            json_path,
            columns,
            alias: self.table_alias()?,
        })))
    }

    fn json_table_column(&mut self) -> Result<JsonTableColumn> {
        if self.is_kw(Kw::Nested) && matches!(self.nth(1).kind, Tk::String | Tk::Word) {
            self.at += 1;
            let _ = self.eat_kw(Kw::Path);
            let path = self.parse_value()?;
            self.expect_kw(Kw::Columns)?;
            return Ok(JsonTableColumn::Nested {
                path,
                columns: self.nested(|parser| parser.parenthesized(Self::json_table_column))?,
            });
        }
        let name = self.parse_ident()?;
        if self.eat_kws(&[Kw::For, Kw::Ordinality]) {
            return Ok(JsonTableColumn::ForOrdinality(name));
        }
        let data_type = self.parse_data_type()?;
        let exists = self.eat_kw(Kw::Exists);
        self.expect_kw(Kw::Path)?;
        let path = self.parse_value()?;
        let (mut on_empty, mut on_error) = (None, None);
        while let Some(fallback) = self.json_fallback()? {
            self.expect_kw(Kw::On)?;
            if self.eat_kw(Kw::Empty) {
                on_empty = Some(fallback);
            } else {
                self.expect_kw(Kw::Error)?;
                on_error = Some(fallback);
            }
        }
        Ok(JsonTableColumn::Named(JsonTableNamedColumn {
            name,
            data_type,
            path,
            exists,
            on_empty,
            on_error,
        }))
    }

    fn xml_table(&mut self) -> Result<TableFactor> {
        self.expect(Tk::LParen)?;
        let row_expression = self.parse_expr()?;
        let mut passing = Vec::new();
        if self.eat_kw(Kw::Passing) {
            let _ = self.eat_kws(&[Kw::By, Kw::Value]);
            passing = self.comma_separated(|parser| {
                let expr = parser.parse_expr()?;
                let alias = if parser.eat_kw(Kw::As) {
                    Some(parser.parse_ident()?)
                } else {
                    None
                };
                Ok(ExprWithAlias { expr, alias })
            })?;
        }
        self.expect_kw(Kw::Columns)?;
        let columns = self.comma_separated(Self::xml_table_column)?;
        self.expect(Tk::RParen)?;
        Ok(TableFactor::XmlTable(Box::new(XmlTable {
            row_expression,
            passing,
            columns,
            alias: self.table_alias()?,
        })))
    }

    fn xml_table_column(&mut self) -> Result<XmlTableColumn> {
        let name = self.parse_ident()?;
        let mut column = XmlTableColumn {
            name,
            data_type: None,
            path: None,
            default: None,
        };
        if self.eat_kws(&[Kw::For, Kw::Ordinality]) {
            return Ok(column);
        }
        column.data_type = Some(self.parse_data_type()?);
        if self.eat_kw(Kw::Path) {
            column.path = Some(self.parse_expr()?);
        }
        if self.eat_kw(Kw::Default) {
            column.default = Some(self.parse_expr()?);
        }
        Ok(column)
    }

    fn pivot(&mut self, table: TableFactor) -> Result<TableFactor> {
        self.expect(Tk::LParen)?;
        let aggregate_functions = self.comma_separated(|parser| {
            let start = parser.peek();
            let expr = parser.expr_with_alias()?;
            if matches!(expr.expr, Expr::Function(_)) {
                return Ok(expr);
            }
            Err(parser.expected_at("an aggregate function", start))
        })?;
        self.expect_kw(Kw::For)?;
        let value_column = if self.eat(Tk::LParen) {
            let columns = self.comma_separated(Self::pivot_column)?;
            self.expect(Tk::RParen)?;
            columns
        } else {
            vec![self.pivot_column()?]
        };
        self.expect_kw(Kw::In)?;
        let values = self.parenthesized(Self::expr_with_alias)?;
        self.expect(Tk::RParen)?;
        Ok(TableFactor::Pivot(Box::new(Pivot {
            table,
            aggregate_functions,
            value_column,
            values,
            alias: self.table_alias()?,
        })))
    }

    fn pivot_column(&mut self) -> Result<Expr> {
        let name = self.parse_object_name()?;
        Ok(match name.0.len() {
            1 => Expr::Identifier(name.last().clone()),
            _ => Expr::CompoundIdentifier(name.0.into_vec()),
        })
    }

    fn unpivot(&mut self, table: TableFactor) -> Result<TableFactor> {
        let include_nulls = match self.kw() {
            Kw::Include => Some(true),
            Kw::Exclude => Some(false),
            _ => None,
        };
        if include_nulls.is_some() {
            self.at += 1;
            self.expect_kw(Kw::Nulls)?;
        }
        self.expect(Tk::LParen)?;
        let value = self.parse_expr()?;
        self.expect_kw(Kw::For)?;
        let name = self.parse_ident()?;
        self.expect_kw(Kw::In)?;
        let columns = self.parenthesized(Self::expr_with_alias)?;
        self.expect(Tk::RParen)?;
        Ok(TableFactor::Unpivot(Box::new(Unpivot {
            table,
            include_nulls,
            value,
            name,
            columns,
            alias: self.table_alias()?,
        })))
    }

    /// Parse the whole text as one query.
    pub fn parse_only_query(&mut self) -> Result<Query> {
        let query = self.parse_query()?;
        self.finish()?;
        Ok(query)
    }

    /// `what` at the next token.
    pub fn syntax(&self, what: &str) -> DbError {
        syntax_at(self.sql, self.peek().start as usize, what)
    }
}

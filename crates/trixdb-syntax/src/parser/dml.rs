//! Statements that change rows.

use trixdb_core::DbError;

use super::{Parser, Result};
use crate::ast::*;
use crate::keyword::Kw;
use crate::lexer::Tk;

impl Parser<'_> {
    pub(super) fn insert(&mut self) -> Result<Statement> {
        let replace_into = self.advance().is(Kw::Replace);
        let mysql = self.dialect.is_mysql();
        let mut ignore = false;
        if mysql {
            let _ = self.eat_kw(Kw::LowPriority)
                || self.eat_kw(Kw::Delayed)
                || self.eat_kw(Kw::HighPriority);
            ignore = self.eat_kw(Kw::Ignore);
        }
        let into = self.eat_kw(Kw::Into);
        if !into && !mysql {
            return Err(self.expected("INTO"));
        }
        let table = self.parse_object_name()?;
        let alias = !matches!(
            self.kw(),
            Kw::Values
                | Kw::Value
                | Kw::Select
                | Kw::With
                | Kw::Default
                | Kw::Set
                | Kw::Partition
                | Kw::Table
        );
        let table_alias = if alias && self.names() {
            let _ = self.eat_kw(Kw::As);
            Some(self.parse_ident()?)
        } else {
            None
        };
        let mut insert = Insert {
            ignore,
            replace_into,
            table,
            table_alias,
            partitions: Vec::new(),
            columns: Vec::new(),
            source: None,
            insert_alias: None,
            on_duplicate: None,
            returning: None,
        };
        if self.eat_kw(Kw::Partition) {
            insert.partitions = self.parse_names()?;
        }
        if self.kind() == Tk::LParen && !self.opens_query() {
            self.at += 1;
            if !(mysql && self.kind() == Tk::RParen) {
                insert.columns = self.comma_separated(Self::parse_object_name)?;
            }
            self.expect(Tk::RParen)?;
        }
        if self.eat_kw(Kw::Partition) {
            insert.partitions = self.parse_names()?;
        }
        if self.eat_kws(&[Kw::Default, Kw::Values]) {
            // No source: every column has its default.
        } else if mysql && self.eat_kw(Kw::Set) {
            let mut row = Vec::new();
            loop {
                let Assignment { target, value } = self.parse_assignment()?;
                let AssignmentTarget::ColumnName(name) = target else {
                    return Err(DbError::Syntax(
                        "INSERT ... SET assigns one column at a time".into(),
                    ));
                };
                insert.columns.push(name);
                row.push(value);
                if !self.eat(Tk::Comma) {
                    break;
                }
            }
            insert.source = Some(Box::new(
                SetExpr::Values(Values {
                    explicit_row: false,
                    rows: vec![row],
                })
                .into(),
            ));
        } else {
            insert.source = Some(Box::new(self.parse_query()?));
        }
        if mysql {
            if self.eat_kw(Kw::As) {
                insert.insert_alias = Some(TableAlias {
                    name: self.parse_ident()?,
                    columns: self.optional_names()?,
                });
            }
            if self.eat_kws(&[Kw::On, Kw::Duplicate, Kw::Key, Kw::Update]) {
                insert.on_duplicate = Some(self.comma_separated(Self::parse_assignment)?);
            }
        }
        insert.returning = self.returning()?;
        Ok(Statement::Insert(Box::new(insert)))
    }

    /// Whether the parenthesis at the cursor opens a query, not column names.
    fn opens_query(&self) -> bool {
        let mut inner = 1;
        while self.nth(inner).kind == Tk::LParen {
            inner += 1;
        }
        matches!(self.nth(inner).kw, Kw::Select | Kw::With | Kw::Values)
            && !matches!(self.nth(inner + 1).kind, Tk::Comma | Tk::RParen)
    }

    /// `RETURNING items [INTO binds]`. The `INTO` binds take no input value:
    /// the statement's rows carry one column for each, in order, and the tree
    /// holds neither.
    fn returning(&mut self) -> Result<Option<Vec<SelectItem>>> {
        if !self.eat_kw(Kw::Returning) {
            return Ok(None);
        }
        let items = self.comma_separated(Self::parse_select_item)?;
        if self.dialect.is_oracle() && self.eat_kw(Kw::Into) {
            let mut targets = 1;
            self.expect(Tk::Bind)?;
            while self.eat(Tk::Comma) {
                self.expect(Tk::Bind)?;
                targets += 1;
            }
            if targets != items.len() {
                return Err(DbError::Syntax(format!(
                    "RETURNING names {} expressions but INTO names {targets} binds",
                    items.len()
                )));
            }
        }
        Ok(Some(items))
    }

    /// `column = expr` or `(column, ...) = expr`
    pub fn parse_assignment(&mut self) -> Result<Assignment> {
        let target = if self.kind() == Tk::LParen {
            AssignmentTarget::Tuple(self.parenthesized(Self::parse_object_name)?)
        } else {
            AssignmentTarget::ColumnName(self.parse_object_name()?)
        };
        if !(self.dialect.is_mysql() && self.eat(Tk::Assign)) {
            self.expect(Tk::Eq)?;
        }
        Ok(Assignment {
            target,
            value: self.parse_expr()?,
        })
    }

    fn condition(&mut self) -> Result<Option<Expr>> {
        if self.eat_kw(Kw::Where) {
            self.parse_expr().map(Some)
        } else {
            Ok(None)
        }
    }

    /// `ORDER BY` and `LIMIT` of a MySQL `UPDATE` or `DELETE`.
    fn row_limit(&mut self) -> Result<(Vec<OrderByExpr>, Option<Expr>)> {
        let mut order_by = Vec::new();
        if !self.dialect.is_mysql() {
            return Ok((order_by, None));
        }
        if self.eat_kws(&[Kw::Order, Kw::By]) {
            order_by = self.comma_separated(Self::parse_order_by_expr)?;
        }
        let limit = if self.eat_kw(Kw::Limit) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok((order_by, limit))
    }

    pub(super) fn update(&mut self) -> Result<Statement> {
        self.expect_kw(Kw::Update)?;
        let mysql = self.dialect.is_mysql();
        let _ = mysql && self.eat_kw(Kw::LowPriority);
        let ignore = mysql && self.eat_kw(Kw::Ignore);
        let tables = if mysql {
            self.comma_separated(Self::parse_table_with_joins)?
        } else {
            vec![self.parse_table_with_joins()?]
        };
        self.expect_kw(Kw::Set)?;
        let assignments = self.comma_separated(Self::parse_assignment)?;
        let from = if self.eat_kw(Kw::From) {
            self.comma_separated(Self::parse_table_with_joins)?
        } else {
            Vec::new()
        };
        let selection = self.condition()?;
        let returning = self.returning()?;
        let (order_by, limit) = self.row_limit()?;
        Ok(Statement::Update(Box::new(Update {
            ignore,
            tables,
            assignments,
            from,
            selection,
            returning,
            order_by,
            limit,
        })))
    }

    pub(super) fn delete(&mut self) -> Result<Statement> {
        self.expect_kw(Kw::Delete)?;
        let mut tables = Vec::new();
        if self.dialect.is_mysql() {
            let _ = self.eat_kw(Kw::LowPriority);
            let _ = self.eat_kw(Kw::Quick);
            let _ = self.eat_kw(Kw::Ignore);
            if !self.eat_kw(Kw::From) {
                tables = self.comma_separated(Self::parse_object_name)?;
                self.expect_kw(Kw::From)?;
            }
        } else {
            let _ = self.eat_kw(Kw::From);
        }
        let from = self.comma_separated(Self::parse_table_with_joins)?;
        let using = if self.eat_kw(Kw::Using) {
            Some(self.comma_separated(Self::parse_table_with_joins)?)
        } else {
            None
        };
        let selection = self.condition()?;
        let returning = self.returning()?;
        let (order_by, limit) = self.row_limit()?;
        Ok(Statement::Delete(Box::new(Delete {
            tables,
            from,
            using,
            selection,
            returning,
            order_by,
            limit,
        })))
    }

    pub(super) fn merge(&mut self) -> Result<Statement> {
        self.expect_kw(Kw::Merge)?;
        let _ = self.eat_kw(Kw::Into);
        let table = self.parse_table_factor()?;
        self.expect_kw(Kw::Using)?;
        let source = self.parse_table_factor()?;
        self.expect_kw(Kw::On)?;
        let on = self.parse_expr()?;
        let mut clauses = Vec::with_capacity(2);
        while self.eat_kw(Kw::When) {
            let clause = self.merge_clause()?;
            clauses.push(clause);
        }
        Ok(Statement::Merge(Box::new(Merge {
            table,
            source,
            on,
            clauses,
            returning: self.returning()?,
        })))
    }

    /// One branch, after `WHEN`.
    fn merge_clause(&mut self) -> Result<MergeClause> {
        let clause_kind = if self.eat_kw(Kw::Not) {
            MergeClauseKind::NotMatched
        } else {
            MergeClauseKind::Matched
        };
        self.expect_kw(Kw::Matched)?;
        let predicate = if self.eat_kw(Kw::And) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        self.expect_kw(Kw::Then)?;
        let action = if clause_kind == MergeClauseKind::NotMatched {
            self.expect_kw(Kw::Insert)?;
            let columns = if self.kind() == Tk::LParen {
                self.parenthesized(Self::parse_object_name)?
            } else {
                Vec::new()
            };
            self.expect_kw(Kw::Values)?;
            MergeAction::Insert(MergeInsertExpr {
                columns,
                values: self.parenthesized(Self::parse_expr)?,
                insert_predicate: self.condition()?,
            })
        } else if self.eat_kw(Kw::Delete) {
            MergeAction::Delete
        } else {
            self.expect_kws(&[Kw::Update, Kw::Set])?;
            let assignments = self.comma_separated(Self::parse_assignment)?;
            let update_predicate = self.condition()?;
            let delete_predicate = if self.eat_kw(Kw::Delete) {
                self.expect_kw(Kw::Where)?;
                Some(self.parse_expr()?)
            } else {
                None
            };
            MergeAction::Update(MergeUpdateExpr {
                assignments,
                update_predicate,
                delete_predicate,
            })
        };
        Ok(MergeClause {
            clause_kind,
            predicate,
            action,
        })
    }
}

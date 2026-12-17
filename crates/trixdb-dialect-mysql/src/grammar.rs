//! Tree adjustments every MySQL statement gets after parsing.

use sqlparser::ast::{
    BinaryOperator, Expr, Ident, JoinConstraint, JoinOperator, ObjectName, Select, Statement,
    TableFactor, TableWithJoins, VisitMut, VisitorMut,
};
use std::ops::ControlFlow;
use trixdb_ir::mysql::SqlModes;

use crate::lexical::form;

/// Bring `statement` into the form the binder reads.
pub fn adjust(statement: &mut Statement, modes: SqlModes) {
    if modes.has(SqlModes::ANSI_QUOTES) {
        respell_quoted_names(statement);
    }
    match statement {
        Statement::Update(update) => {
            joined_conditions(std::slice::from_mut(&mut update.table));
            update.selection.iter_mut().for_each(condition);
        }
        Statement::Delete(delete) => {
            delete.selection.iter_mut().for_each(condition);
        }
        _ => {}
    }
    let _ = statement.visit(&mut Conditions);
}

/// A name in double quotes is compared as any other name: the binder gives an
/// exact spelling only to names the frontend makes itself.
fn respell_quoted_names(statement: &mut Statement) {
    fn plain(ident: &mut Ident) {
        if ident.quote_style == Some('"') {
            ident.quote_style = Some('`');
        }
    }
    fn plain_name(name: &mut ObjectName) {
        for part in &mut name.0 {
            if let sqlparser::ast::ObjectNamePart::Identifier(ident) = part {
                plain(ident);
            }
        }
    }
    struct Names;
    impl VisitorMut for Names {
        type Break = ();

        fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            match expr {
                Expr::Identifier(ident) => plain(ident),
                Expr::CompoundIdentifier(parts) => parts.iter_mut().for_each(plain),
                Expr::Function(function) => plain_name(&mut function.name),
                _ => {}
            }
            ControlFlow::Continue(())
        }

        fn post_visit_relation(&mut self, relation: &mut ObjectName) -> ControlFlow<()> {
            plain_name(relation);
            ControlFlow::Continue(())
        }

        fn post_visit_table_factor(&mut self, factor: &mut TableFactor) -> ControlFlow<()> {
            if let TableFactor::Table { alias, .. } | TableFactor::Derived { alias, .. } = factor
                && let Some(alias) = alias
            {
                plain(&mut alias.name);
                alias
                    .columns
                    .iter_mut()
                    .for_each(|column| plain(&mut column.name));
            }
            ControlFlow::Continue(())
        }

        fn post_visit_select(&mut self, select: &mut Select) -> ControlFlow<()> {
            for item in &mut select.projection {
                if let sqlparser::ast::SelectItem::ExprWithAlias { alias, .. } = item {
                    plain(alias);
                }
            }
            ControlFlow::Continue(())
        }
    }
    let _ = statement.visit(&mut Names);
    if let Statement::CreateTable(create) = statement {
        create
            .columns
            .iter_mut()
            .for_each(|column| plain(&mut column.name));
    }
    if let Statement::Insert(insert) = statement {
        insert.columns.iter_mut().for_each(plain_name);
    }
}

/// Marks the conditions of every query block.
struct Conditions;

impl VisitorMut for Conditions {
    type Break = ();

    fn post_visit_select(&mut self, select: &mut Select) -> ControlFlow<()> {
        select.selection.iter_mut().for_each(condition);
        select.having.iter_mut().for_each(condition);
        joined_conditions(&mut select.from);
        ControlFlow::Continue(())
    }
}

fn joined_conditions(from: &mut [TableWithJoins]) {
    for table in from {
        if let TableFactor::NestedJoin {
            table_with_joins, ..
        } = &mut table.relation
        {
            joined_conditions(std::slice::from_mut(table_with_joins));
        }
        for join in &mut table.joins {
            if let TableFactor::NestedJoin {
                table_with_joins, ..
            } = &mut join.relation
            {
                joined_conditions(std::slice::from_mut(table_with_joins));
            }
            if let JoinOperator::Join(constraint)
            | JoinOperator::Inner(constraint)
            | JoinOperator::Left(constraint)
            | JoinOperator::LeftOuter(constraint)
            | JoinOperator::Right(constraint)
            | JoinOperator::RightOuter(constraint)
            | JoinOperator::CrossJoin(constraint)
            | JoinOperator::StraightJoin(constraint) = &mut join.join_operator
                && let JoinConstraint::On(on) = constraint
            {
                condition(on);
            }
        }
    }
}

/// Have a value that stands as a condition tested for truth: MySQL takes any
/// value there, the engine only numbers and truth values.
fn condition(expr: &mut Expr) {
    match expr {
        Expr::Nested(inner) => condition(inner),
        Expr::BinaryOp { left, op, right }
            if matches!(op, BinaryOperator::And | BinaryOperator::Or) =>
        {
            condition(left);
            condition(right);
        }
        // Already a truth value.
        Expr::BinaryOp {
            op:
                BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Lt
                | BinaryOperator::LtEq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq
                | BinaryOperator::Spaceship
                | BinaryOperator::Xor,
            ..
        }
        | Expr::UnaryOp {
            op: sqlparser::ast::UnaryOperator::Not,
            ..
        }
        | Expr::IsNull(_)
        | Expr::IsNotNull(_)
        | Expr::IsTrue(_)
        | Expr::IsNotTrue(_)
        | Expr::IsFalse(_)
        | Expr::IsNotFalse(_)
        | Expr::IsUnknown(_)
        | Expr::IsNotUnknown(_)
        | Expr::Between { .. }
        | Expr::InList { .. }
        | Expr::InSubquery { .. }
        | Expr::Like { .. }
        | Expr::RLike { .. }
        | Expr::Exists { .. }
        | Expr::AnyOp { .. }
        | Expr::AllOp { .. } => {}
        other => {
            let value = std::mem::replace(
                other,
                Expr::value(sqlparser::ast::Value::Null),
            );
            *other = form("TRUTH", vec![value]);
        }
    }
}

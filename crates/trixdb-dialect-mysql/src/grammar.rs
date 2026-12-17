//! MySQL grammar beyond sqlparser: statement parsing passes, the `MOD` and
//! operator respellings, JSON arrow precedence and tree adjustments.

use sqlparser::ast::{
    BinaryOperator, Expr, Ident, JoinConstraint, JoinOperator, ObjectName, Select, Statement,
    TableFactor, TableWithJoins, Value, VisitMut, VisitorMut,
};
use sqlparser::dialect::MySqlDialect;
use sqlparser::parser::Parser;
use std::ops::ControlFlow;
use trixdb_core::DbError;
use trixdb_ir::mysql::SqlModes;

use crate::headings::respell_mod;
use crate::lexical::form;
/// Parse one MySQL statement. `parse_with` tokenizes and parses one text
/// variant and returns the bind layout alongside.
pub fn parse_statements<L>(
    sql: &str,
    parse_with: impl Fn(&str) -> Result<(Vec<Statement>, L), DbError>,
) -> Result<(Vec<Statement>, L), DbError> {
    let (mut statements, layout) = match parse_with(sql) {
        Ok(parsed) => parsed,
        // `a MOD b` is MySQL's spelling of `a % b`; sqlparser reads the
        // keyword as an alias. Same-width respelling keeps the error positions
        // and the bind layout.
        Err(first_error) => match respell_mod(sql) {
            Some(respelled) => parse_with(&respelled)?,
            None => return Err(first_error),
        },
    };
    if sql.contains("->") {
        let _: std::ops::ControlFlow<()> =
            sqlparser::ast::visit_expressions_mut(&mut statements, |expr| {
                regroup_json_arrow(expr);
                std::ops::ControlFlow::Continue(())
            });
    }
    Ok((statements, layout))
}

const LEFT: &str = "__TRIXDB_LEFT";
const RIGHT: &str = "__TRIXDB_RIGHT";

/// `<=>`, `XOR` and `DIV`, spelled with the operators the engine evaluates.
/// The operands are placed into the tree of a fixed template; nothing of the
/// statement is formatted back to text.
pub fn lower_operator(
    left: &Expr,
    op: &BinaryOperator,
    right: &Expr,
) -> Option<Result<Expr, DbError>> {
    let template = match op {
        BinaryOperator::Spaceship => {
            "CASE WHEN (__TRIXDB_LEFT) IS NULL AND (__TRIXDB_RIGHT) IS NULL THEN 1 \
             WHEN (__TRIXDB_LEFT) IS NULL OR (__TRIXDB_RIGHT) IS NULL THEN 0 \
             WHEN (__TRIXDB_LEFT) = (__TRIXDB_RIGHT) THEN 1 ELSE 0 END"
        }
        BinaryOperator::Xor => {
            "CASE WHEN (__TRIXDB_LEFT) IS NULL OR (__TRIXDB_RIGHT) IS NULL THEN NULL \
             WHEN ((__TRIXDB_LEFT) <> 0) = ((__TRIXDB_RIGHT) <> 0) THEN 0 ELSE 1 END"
        }
        BinaryOperator::MyIntegerDivide => {
            "CAST(TRUNCATE((__TRIXDB_LEFT) / (__TRIXDB_RIGHT), 0) AS SIGNED)"
        }
        _ => return None,
    };
    let parsed = Parser::new(&MySqlDialect {})
        .try_with_sql(template)
        .and_then(|mut parser| parser.parse_expr());
    Some(match parsed {
        Ok(mut expr) => {
            let _: std::ops::ControlFlow<()> =
                sqlparser::ast::visit_expressions_mut(&mut expr, |node| {
                    if let Expr::Identifier(ident) = node {
                        if ident.value == LEFT {
                            *node = left.clone();
                        } else if ident.value == RIGHT {
                            *node = right.clone();
                        }
                    }
                    std::ops::ControlFlow::Continue(())
                });
            Ok(expr)
        }
        Err(error) => Err(DbError::Internal(error.to_string())),
    })
}

/// sqlparser reads `doc->>'$.a' = 1` as `doc->>('$.a' = 1)`, and `1 = doc->'$.a'`
/// as `(1 = doc)->'$.a'`. The arrow takes a column on its left and a path on
/// its right, so move whatever else it captured back outside.
fn regroup_json_arrow(expr: &mut Expr) {
    let Expr::BinaryOp { left, op, right } = expr else {
        return;
    };
    if !matches!(op, BinaryOperator::Arrow | BinaryOperator::LongArrow) {
        return;
    }
    let op = op.clone();
    if leftmost(right).is_some() {
        let mut outer = std::mem::replace(right.as_mut(), Expr::value(Value::Null));
        let slot = leftmost(&mut outer).expect("checked above");
        let path = std::mem::replace(slot, Expr::value(Value::Null));
        *slot = Expr::BinaryOp {
            left: left.clone(),
            op,
            right: Box::new(path),
        };
        *expr = outer;
        // The new arrow may still hold a comparison on its left.
        if let Some(inner) = leftmost(expr) {
            regroup_json_arrow(inner);
        }
    } else if matches!(left.as_ref(), Expr::BinaryOp { .. }) {
        let path = right.clone();
        let mut outer = std::mem::replace(left.as_mut(), Expr::value(Value::Null));
        let mut slot = &mut outer;
        while let Expr::BinaryOp { right, .. } = slot {
            slot = right;
        }
        let column = std::mem::replace(slot, Expr::value(Value::Null));
        *slot = Expr::BinaryOp {
            left: Box::new(column),
            op,
            right: path,
        };
        *expr = outer;
    }
}

/// The leftmost operand of a predicate or arithmetic expression, if `expr` is
/// one.
fn leftmost(expr: &mut Expr) -> Option<&mut Expr> {
    let inner = match expr {
        Expr::BinaryOp { left, .. } => left,
        Expr::Like { expr, .. }
        | Expr::InList { expr, .. }
        | Expr::InSubquery { expr, .. }
        | Expr::Between { expr, .. }
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr) => expr,
        _ => return None,
    };
    if is_operator(inner) {
        leftmost(inner)
    } else {
        Some(inner)
    }
}

fn is_operator(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::BinaryOp { .. }
            | Expr::Like { .. }
            | Expr::InList { .. }
            | Expr::InSubquery { .. }
            | Expr::Between { .. }
            | Expr::IsNull(_)
            | Expr::IsNotNull(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_operators_lower_without_respelling_their_operands() {
        let column = Expr::Identifier(sqlparser::ast::Ident::new("__TRIXDB_RIGHT_side"));
        let one = Expr::value(Value::Number("1".into(), false));
        for op in [
            BinaryOperator::Spaceship,
            BinaryOperator::Xor,
            BinaryOperator::MyIntegerDivide,
        ] {
            let lowered = lower_operator(&column, &op, &one).unwrap().unwrap();
            assert!(
                lowered.to_string().contains("__TRIXDB_RIGHT_side"),
                "{lowered}"
            );
            assert!(!lowered.to_string().contains("__TRIXDB_LEFT"), "{lowered}");
        }
        assert!(lower_operator(&column, &BinaryOperator::Plus, &one).is_none());
    }

    fn parse(sql: &str) -> Result<(Vec<Statement>, ()), DbError> {
        Parser::parse_sql(&MySqlDialect {}, sql)
            .map(|statements| (statements, ()))
            .map_err(|error| DbError::Syntax(error.to_string()))
    }

    #[test]
    fn mod_keyword_is_respelled_on_retry() {
        let (statements, ()) = parse_statements("SELECT 7 MOD 3", parse).unwrap();
        assert!(statements[0].to_string().contains('%'), "{}", statements[0]);
    }
}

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
            let value = std::mem::replace(other, Expr::value(sqlparser::ast::Value::Null));
            *other = form("TRUTH", vec![value]);
        }
    }
}

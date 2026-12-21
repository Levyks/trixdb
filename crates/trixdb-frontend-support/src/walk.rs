//! Share sqlparser's recursive AST walk across frontend passes.
//!
//! Each concrete visitor otherwise instantiates the entire statement grammar,
//! including recursion guards, even for a small expression predicate. Erase
//! only the callback type. sqlparser still owns traversal and early exit.

use sqlparser::ast::{
    Expr, ObjectName, Query, Select, Statement, TableFactor, ValueWithSpan, Visit, VisitMut,
    Visitor, VisitorMut,
};
use std::ops::ControlFlow;

struct Read<'a>(&'a mut dyn Visitor<Break = ()>);
struct Write<'a>(&'a mut dyn VisitorMut<Break = ()>);

// Forward all hooks in the pinned sqlparser visitor traits, in both modes.
macro_rules! hooks {
    ($($hook:ident: $ty:ty),* $(,)?) => {
        impl Visitor for Read<'_> {
            type Break = ();
            $(fn $hook(&mut self, value: &$ty) -> ControlFlow<()> {
                self.0.$hook(value)
            })*
        }
        impl VisitorMut for Write<'_> {
            type Break = ();
            $(fn $hook(&mut self, value: &mut $ty) -> ControlFlow<()> {
                self.0.$hook(value)
            })*
        }
    }
}
hooks! {
    pre_visit_query: Query, post_visit_query: Query,
    pre_visit_select: Select, post_visit_select: Select,
    pre_visit_relation: ObjectName, post_visit_relation: ObjectName,
    pre_visit_table_factor: TableFactor, post_visit_table_factor: TableFactor,
    pre_visit_expr: Expr, post_visit_expr: Expr,
    pre_visit_statement: Statement, post_visit_statement: Statement,
    pre_visit_value: ValueWithSpan, post_visit_value: ValueWithSpan,
}

pub fn visit<T: Visit + ?Sized>(
    tree: &T,
    visitor: &mut dyn Visitor<Break = ()>,
) -> ControlFlow<()> {
    tree.visit(&mut Read(visitor))
}

pub fn visit_mut<T: VisitMut + ?Sized>(
    tree: &mut T,
    visitor: &mut dyn VisitorMut<Break = ()>,
) -> ControlFlow<()> {
    tree.visit(&mut Write(visitor))
}

// Read-only expression and relation callbacks run before children. Mutating
// callbacks run after children so replacements are not visited again.
pub fn visit_expressions<T: Visit, B>(
    tree: &T,
    mut f: impl FnMut(&Expr) -> ControlFlow<B>,
) -> ControlFlow<B> {
    struct Expressions<F>(F);
    impl<F: FnMut(&Expr) -> ControlFlow<()>> Visitor for Expressions<F> {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            (self.0)(expr)
        }
    }
    let mut result = ControlFlow::Continue(());
    let _ = visit(
        tree,
        &mut Expressions(|expr: &Expr| {
            result = f(expr);
            if result.is_break() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }),
    );
    result
}

pub fn visit_expressions_mut<T: VisitMut>(
    tree: &mut T,
    f: impl FnMut(&mut Expr) -> ControlFlow<()>,
) -> ControlFlow<()> {
    struct Expressions<F>(F);
    impl<F: FnMut(&mut Expr) -> ControlFlow<()>> VisitorMut for Expressions<F> {
        type Break = ();
        fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            (self.0)(expr)
        }
    }
    visit_mut(tree, &mut Expressions(f))
}

pub fn visit_relations<T: Visit>(
    tree: &T,
    f: impl FnMut(&ObjectName) -> ControlFlow<()>,
) -> ControlFlow<()> {
    struct Relations<F>(F);
    impl<F: FnMut(&ObjectName) -> ControlFlow<()>> Visitor for Relations<F> {
        type Break = ();
        fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
            (self.0)(relation)
        }
    }
    visit(tree, &mut Relations(f))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlparser::{dialect::GenericDialect, parser::Parser};

    #[test]
    fn walks_keep_order_and_stop_with_the_original_error() {
        let mut tree = Parser::parse_sql(&GenericDialect {}, "SELECT a + b, c FROM t").unwrap();
        let mut seen = Vec::new();
        let result = visit_expressions(&tree, |expr| {
            seen.push(expr.to_string());
            if matches!(expr, Expr::Identifier(_)) {
                ControlFlow::Break("stop")
            } else {
                ControlFlow::Continue(())
            }
        });
        assert_eq!(result, ControlFlow::Break("stop"));
        assert_eq!(seen, ["a + b", "a"]);

        seen.clear();
        let _ = visit_expressions_mut(&mut tree, |expr| {
            seen.push(expr.to_string());
            if let Expr::Identifier(id) = expr {
                id.value.make_ascii_uppercase();
            }
            ControlFlow::Continue(())
        });
        assert_eq!(seen, ["a", "b", "A + B", "c"]);
        assert_eq!(tree[0].to_string(), "SELECT A + B, C FROM t");
    }
}

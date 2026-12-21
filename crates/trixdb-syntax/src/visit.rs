//! Walks over the tree that a visitor can hook into.
//!
//! Children are visited in the order the tree declares them. The visitor is a
//! trait object: the walk itself is compiled once, not once per visitor. A
//! parsed tree is no higher than [`MAX_DEPTH`](crate::MAX_DEPTH), so the walk
//! recurses.

use std::ops::ControlFlow;

use crate::ast::*;

type Flow = ControlFlow<()>;

macro_rules! hooks {
    ($visitor:ident $($m:tt)?) => {
        pub trait $visitor {
            hooks!(@ [$($m)?]
                pre_visit_query post_visit_query Query,
                pre_visit_select post_visit_select Select,
                pre_visit_relation post_visit_relation ObjectName,
                pre_visit_table_factor post_visit_table_factor TableFactor,
                pre_visit_expr post_visit_expr Expr,
                pre_visit_statement post_visit_statement Statement,
                pre_visit_value post_visit_value Value,
            );
        }
    };
    (@ $m:tt $($pre:ident $post:ident $node:ident,)*) => {
        $(hooks!(% $m $pre $node); hooks!(% $m $post $node);)*
    };
    (% [$($m:tt)?] $hook:ident $node:ident) => {
        fn $hook(&mut self, _node: &$($m)? $node) -> Flow {
            Flow::Continue(())
        }
    };
}
hooks!(Visitor);
hooks!(VisitorMut mut);

/// The walk of every node, for shared and for exclusive references alike.
macro_rules! walks {
    ($walk:ident $visit:ident $visitor:ident $($m:tt)?) => {
        pub trait $walk {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow;
        }

        impl<T: $walk + ?Sized> $walk for Box<T> {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                (**self).$visit(v)
            }
        }
        impl<T: $walk> $walk for Option<T> {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match self {
                    Some(node) => node.$visit(v),
                    None => Flow::Continue(()),
                }
            }
        }
        impl<T: $walk> $walk for Vec<T> {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                for node in self {
                    node.$visit(v)?;
                }
                Flow::Continue(())
            }
        }
        impl<T: $walk> $walk for [T] {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                for node in self {
                    node.$visit(v)?;
                }
                Flow::Continue(())
            }
        }

        impl $walk for Value {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                v.pre_visit_value(self)?;
                v.post_visit_value(self)
            }
        }
        impl $walk for Statement {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                v.pre_visit_statement(self)?;
                match self {
                    Statement::Query(query) => query.$visit(v)?,
                    Statement::Insert(insert) => insert.$visit(v)?,
                    Statement::Update(update) => update.$visit(v)?,
                    Statement::Delete(delete) => delete.$visit(v)?,
                    Statement::Merge(merge) => merge.$visit(v)?,
                    Statement::CreateTable(create) => create.$visit(v)?,
                    Statement::CreateView(create) => create.query.$visit(v)?,
                    Statement::CreateIndex(create) => {
                        relation!(v, &$($m)? create.table_name);
                        create.columns.$visit(v)?;
                    }
                    Statement::CreateSequence(create) => create.options.$visit(v)?,
                    Statement::AlterTable(alter) => {
                        relation!(v, &$($m)? alter.name);
                        alter.operations.$visit(v)?;
                    }
                    Statement::Truncate { name, .. }
                    | Statement::Analyze(Some(name))
                    | Statement::ExplainTable(name) => relation!(v, name),
                    Statement::Explain(explain) => explain.statement.$visit(v)?,
                    Statement::Show(show) => {
                        if let Some(ShowFilter::Where(expr)) = &$($m)? show.filter {
                            expr.$visit(v)?;
                        }
                    }
                    Statement::LockTables(locks) => {
                        for lock in locks {
                            relation!(v, &$($m)? lock.table);
                        }
                    }
                    Statement::SetVariables(settings) => {
                        for setting in settings {
                            setting.value.$visit(v)?;
                        }
                    }
                    Statement::CreateDatabase { .. }
                    | Statement::Drop(_)
                    | Statement::RenameTable(_)
                    | Statement::Analyze(None)
                    | Statement::Use(_)
                    | Statement::UnlockTables
                    | Statement::SetTransaction(_)
                    | Statement::StartTransaction(_)
                    | Statement::Commit { .. }
                    | Statement::Rollback { .. }
                    | Statement::Savepoint(_)
                    | Statement::ReleaseSavepoint(_)
                    | Statement::Extension => {}
                }
                v.post_visit_statement(self)
            }
        }
        impl $walk for Insert {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                relation!(v, &$($m)? self.table);
                self.source.$visit(v)?;
                self.on_duplicate.$visit(v)?;
                self.returning.$visit(v)
            }
        }
        impl $walk for Assignment {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                self.value.$visit(v)
            }
        }
        impl $walk for Update {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                self.tables.$visit(v)?;
                self.assignments.$visit(v)?;
                self.from.$visit(v)?;
                self.selection.$visit(v)?;
                self.returning.$visit(v)?;
                self.order_by.$visit(v)?;
                self.limit.$visit(v)
            }
        }
        impl $walk for Delete {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                self.from.$visit(v)?;
                self.using.$visit(v)?;
                self.selection.$visit(v)?;
                self.returning.$visit(v)?;
                self.order_by.$visit(v)?;
                self.limit.$visit(v)
            }
        }
        impl $walk for Merge {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                self.table.$visit(v)?;
                self.source.$visit(v)?;
                self.on.$visit(v)?;
                self.clauses.$visit(v)?;
                self.returning.$visit(v)
            }
        }
        impl $walk for MergeClause {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                self.predicate.$visit(v)?;
                match &$($m)? self.action {
                    MergeAction::Insert(insert) => {
                        insert.values.$visit(v)?;
                        insert.insert_predicate.$visit(v)
                    }
                    MergeAction::Update(update) => {
                        update.assignments.$visit(v)?;
                        update.update_predicate.$visit(v)?;
                        update.delete_predicate.$visit(v)
                    }
                    MergeAction::Delete => Flow::Continue(()),
                }
            }
        }

        impl $walk for Stored {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                self.expr.$visit(v)
            }
        }
        impl $walk for CreateTable {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                relation!(v, &$($m)? self.name);
                self.columns.$visit(v)?;
                self.constraints.$visit(v)?;
                self.query.$visit(v)?;
                if let Some(like) = &$($m)? self.like {
                    relation!(v, like);
                }
                Flow::Continue(())
            }
        }
        impl $walk for ColumnDef {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                for option in &$($m)? self.options {
                    match &$($m)? option.option {
                        ColumnOption::Default { value: stored, .. }
                        | ColumnOption::Generated { expr: stored, .. }
                        | ColumnOption::Check(stored) => stored.$visit(v)?,
                        ColumnOption::Identity { options, .. } => options.$visit(v)?,
                        ColumnOption::ForeignKey(key) => relation!(v, &$($m)? key.table),
                        ColumnOption::OnUpdate(expr) => expr.$visit(v)?,
                        ColumnOption::Null
                        | ColumnOption::NotNull
                        | ColumnOption::AutoIncrement
                        | ColumnOption::PrimaryKey
                        | ColumnOption::Unique
                        | ColumnOption::CharacterSet(_)
                        | ColumnOption::Collation(_)
                        | ColumnOption::Comment(_)
                        | ColumnOption::Invisible
                        | ColumnOption::Visible => {}
                    }
                }
                Flow::Continue(())
            }
        }
        impl $walk for TableConstraint {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match &$($m)? self.kind {
                    ConstraintKind::PrimaryKey(key)
                    | ConstraintKind::Unique(key)
                    | ConstraintKind::Index(key)
                    | ConstraintKind::Fulltext(key)
                    | ConstraintKind::Spatial(key) => key.columns.$visit(v)?,
                    ConstraintKind::Check(stored) => stored.$visit(v)?,
                    ConstraintKind::ForeignKey { references, .. } => {
                        relation!(v, &$($m)? references.table);
                    }
                }
                Flow::Continue(())
            }
        }
        impl $walk for IndexColumn {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                self.key.$visit(v)
            }
        }
        impl $walk for SequenceOption {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match self {
                    SequenceOption::IncrementBy(expr)
                    | SequenceOption::StartWith(expr)
                    | SequenceOption::MinValue(Some(expr))
                    | SequenceOption::MaxValue(Some(expr))
                    | SequenceOption::Cache(Some(expr)) => expr.$visit(v),
                    SequenceOption::MinValue(None)
                    | SequenceOption::MaxValue(None)
                    | SequenceOption::Cache(None)
                    | SequenceOption::Cycle(_)
                    | SequenceOption::Order(_) => Flow::Continue(()),
                }
            }
        }
        impl $walk for AlterTableOperation {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match self {
                    AlterTableOperation::AddColumn { column, .. }
                    | AlterTableOperation::ModifyColumn { column, .. }
                    | AlterTableOperation::ChangeColumn { column, .. } => column.$visit(v),
                    AlterTableOperation::AddConstraint(constraint) => constraint.$visit(v),
                    AlterTableOperation::AlterColumn {
                        change: AlterColumn::SetDefault(stored),
                        ..
                    } => stored.$visit(v),
                    _ => Flow::Continue(()),
                }
            }
        }

        impl $walk for Query {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                v.pre_visit_query(self)?;
                if let Some(with) = &$($m)? self.with {
                    for cte in &$($m)? with.cte_tables {
                        cte.query.$visit(v)?;
                    }
                }
                self.body.$visit(v)?;
                self.order_by.$visit(v)?;
                match &$($m)? self.limit_clause {
                    Some(LimitClause::LimitOffset { limit, offset }) => {
                        limit.$visit(v)?;
                        offset.$visit(v)?;
                    }
                    Some(LimitClause::OffsetCommaLimit { offset, limit }) => {
                        offset.$visit(v)?;
                        limit.$visit(v)?;
                    }
                    None => {}
                }
                if let Some(fetch) = &$($m)? self.fetch {
                    fetch.quantity.$visit(v)?;
                }
                v.post_visit_query(self)
            }
        }
        impl $walk for SetExpr {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match self {
                    SetExpr::Select(select) => select.$visit(v)?,
                    SetExpr::Query(query) => query.$visit(v)?,
                    SetExpr::SetOperation { left, right, .. } => {
                        left.$visit(v)?;
                        right.$visit(v)?;
                    }
                    SetExpr::Values(values) => values.rows.$visit(v)?,
                    SetExpr::Table(name) => relation!(v, name),
                }
                Flow::Continue(())
            }
        }
        impl $walk for Select {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                v.pre_visit_select(self)?;
                self.projection.$visit(v)?;
                self.from.$visit(v)?;
                self.selection.$visit(v)?;
                for kind in &$($m)? self.connect_by {
                    match kind {
                        ConnectByKind::ConnectBy { relationships, .. } => {
                            relationships.$visit(v)?;
                        }
                        ConnectByKind::StartWith(expr) => expr.$visit(v)?,
                    }
                }
                if let GroupByExpr::Expressions(keys, _) = &$($m)? self.group_by {
                    keys.$visit(v)?;
                }
                self.having.$visit(v)?;
                for window in &$($m)? self.named_window {
                    window.window.$visit(v)?;
                }
                self.qualify.$visit(v)?;
                v.post_visit_select(self)
            }
        }
        impl $walk for SelectItem {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match self {
                    SelectItem::UnnamedExpr { expr, .. }
                    | SelectItem::ExprWithAlias { expr, .. } => expr.$visit(v),
                    SelectItem::Wildcard | SelectItem::QualifiedWildcard(_) => Flow::Continue(()),
                }
            }
        }
        impl $walk for OrderBy {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match &$($m)? self.kind {
                    OrderByKind::All(_) => Flow::Continue(()),
                    OrderByKind::Expressions(keys) => keys.$visit(v),
                }
            }
        }
        impl $walk for OrderByExpr {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                self.expr.$visit(v)
            }
        }
        impl $walk for TableWithJoins {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                self.relation.$visit(v)?;
                self.joins.$visit(v)
            }
        }
        impl $walk for Join {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                self.relation.$visit(v)?;
                self.join_operator.$visit(v)
            }
        }
        impl $walk for JoinOperator {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match self {
                    JoinOperator::Inner(on)
                    | JoinOperator::LeftOuter(on)
                    | JoinOperator::RightOuter(on)
                    | JoinOperator::FullOuter(on)
                    | JoinOperator::CrossJoin(on)
                    | JoinOperator::StraightJoin(on)
                    | JoinOperator::LeftAnti(on) => match on {
                        JoinConstraint::On(expr) => expr.$visit(v),
                        JoinConstraint::Using(_)
                        | JoinConstraint::Natural
                        | JoinConstraint::None => Flow::Continue(()),
                    },
                    JoinOperator::CrossApply | JoinOperator::OuterApply => Flow::Continue(()),
                }
            }
        }
        impl $walk for ExprWithAlias {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                self.expr.$visit(v)
            }
        }
        impl $walk for TableFactor {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                v.pre_visit_table_factor(self)?;
                match self {
                    TableFactor::Table { name, args, .. } => {
                        relation!(v, name);
                        args.$visit(v)?;
                    }
                    TableFactor::Derived { subquery, .. } => subquery.$visit(v)?,
                    TableFactor::TableFunction { expr, .. } => expr.$visit(v)?,
                    TableFactor::NestedJoin {
                        table_with_joins, ..
                    } => table_with_joins.$visit(v)?,
                    TableFactor::Pivot(pivot) => {
                        pivot.table.$visit(v)?;
                        pivot.aggregate_functions.$visit(v)?;
                        pivot.value_column.$visit(v)?;
                        pivot.values.$visit(v)?;
                    }
                    TableFactor::Unpivot(unpivot) => {
                        unpivot.table.$visit(v)?;
                        unpivot.value.$visit(v)?;
                        unpivot.columns.$visit(v)?;
                    }
                    TableFactor::JsonTable(table) => {
                        table.json_expr.$visit(v)?;
                        table.json_path.$visit(v)?;
                        table.columns.$visit(v)?;
                    }
                    TableFactor::XmlTable(table) => {
                        table.row_expression.$visit(v)?;
                        table.passing.$visit(v)?;
                        for column in &$($m)? table.columns {
                            column.path.$visit(v)?;
                            column.default.$visit(v)?;
                        }
                    }
                }
                v.post_visit_table_factor(self)
            }
        }
        impl $walk for JsonTableColumn {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match self {
                    JsonTableColumn::Named(column) => {
                        column.path.$visit(v)?;
                        column.on_empty.$visit(v)?;
                        column.on_error.$visit(v)
                    }
                    JsonTableColumn::ForOrdinality(_) => Flow::Continue(()),
                    JsonTableColumn::Nested { path, columns } => {
                        path.$visit(v)?;
                        columns.$visit(v)
                    }
                }
            }
        }
        impl $walk for JsonFallback {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match self {
                    JsonFallback::Default(expr) => expr.$visit(v),
                    JsonFallback::Null | JsonFallback::Error => Flow::Continue(()),
                }
            }
        }

        impl $walk for Expr {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                v.pre_visit_expr(self)?;
                match self {
                    Expr::Identifier(_) | Expr::CompoundIdentifier(_) => {}
                    Expr::Value(value) | Expr::TypedString { value, .. } => value.$visit(v)?,
                    Expr::Nested(expr)
                    | Expr::UnaryOp { expr, .. }
                    | Expr::IsNull(expr)
                    | Expr::IsNotNull(expr)
                    | Expr::IsTrue(expr)
                    | Expr::IsNotTrue(expr)
                    | Expr::IsFalse(expr)
                    | Expr::IsNotFalse(expr)
                    | Expr::IsUnknown(expr)
                    | Expr::IsNotUnknown(expr)
                    | Expr::Cast { expr, .. }
                    | Expr::Extract { expr, .. }
                    | Expr::Collate { expr, .. }
                    | Expr::OuterJoin(expr)
                    | Expr::Prior(expr)
                    | Expr::ConnectByRoot(expr) => expr.$visit(v)?,
                    Expr::Tuple(items) => items.$visit(v)?,
                    Expr::BinaryOp { left, right, .. } | Expr::Quantified { left, right, .. } => {
                        left.$visit(v)?;
                        right.$visit(v)?;
                    }
                    Expr::InList { expr, list, .. } => {
                        expr.$visit(v)?;
                        list.$visit(v)?;
                    }
                    Expr::InSubquery { expr, subquery, .. } => {
                        expr.$visit(v)?;
                        subquery.$visit(v)?;
                    }
                    Expr::Between {
                        expr, low, high, ..
                    } => {
                        expr.$visit(v)?;
                        low.$visit(v)?;
                        high.$visit(v)?;
                    }
                    Expr::Like {
                        expr,
                        pattern,
                        escape,
                        ..
                    } => {
                        expr.$visit(v)?;
                        pattern.$visit(v)?;
                        escape.$visit(v)?;
                    }
                    Expr::RLike { expr, pattern, .. } => {
                        expr.$visit(v)?;
                        pattern.$visit(v)?;
                    }
                    Expr::Exists { subquery, .. } | Expr::Subquery(subquery) => {
                        subquery.$visit(v)?;
                    }
                    Expr::Case {
                        operand,
                        conditions,
                        else_result,
                    } => {
                        operand.$visit(v)?;
                        for when in conditions {
                            when.condition.$visit(v)?;
                            when.result.$visit(v)?;
                        }
                        else_result.$visit(v)?;
                    }
                    Expr::Interval(interval) => interval.value.$visit(v)?,
                    Expr::AtTimeZone {
                        timestamp,
                        time_zone,
                    } => {
                        timestamp.$visit(v)?;
                        time_zone.$visit(v)?;
                    }
                    Expr::Position { expr, r#in } => {
                        expr.$visit(v)?;
                        r#in.$visit(v)?;
                    }
                    Expr::Trim { what, expr, .. } => {
                        what.$visit(v)?;
                        expr.$visit(v)?;
                    }
                    Expr::Function(call) => call.$visit(v)?,
                    Expr::Rollup(sets) | Expr::Cube(sets) | Expr::GroupingSets(sets) => {
                        sets.$visit(v)?;
                    }
                    Expr::MySql(expr) => expr.$visit(v)?,
                }
                v.post_visit_expr(self)
            }
        }
        impl $walk for MySqlExpr {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match self {
                    MySqlExpr::Truth(expr)
                    | MySqlExpr::GetFormat { style: expr, .. }
                    | MySqlExpr::ConvertUsing { expr, .. }
                    | MySqlExpr::WeightString { expr, .. } => expr.$visit(v),
                    MySqlExpr::IntervalIndex(args) | MySqlExpr::Char { args, .. } => {
                        args.$visit(v)
                    }
                    MySqlExpr::TimestampAdd {
                        amount: first,
                        instant: second,
                        ..
                    }
                    | MySqlExpr::TimestampDiff {
                        from: first,
                        to: second,
                        ..
                    }
                    | MySqlExpr::MemberOf {
                        value: first,
                        array: second,
                    }
                    | MySqlExpr::SoundsLike {
                        left: first,
                        right: second,
                    } => {
                        first.$visit(v)?;
                        second.$visit(v)
                    }
                    MySqlExpr::Introduced { value, .. } => value.$visit(v),
                    MySqlExpr::JsonValue {
                        document,
                        path,
                        on_empty,
                        on_error,
                    } => {
                        document.$visit(v)?;
                        path.$visit(v)?;
                        on_empty.$visit(v)?;
                        on_error.$visit(v)
                    }
                    MySqlExpr::Match { columns, query, .. } => {
                        columns.$visit(v)?;
                        query.$visit(v)
                    }
                }
            }
        }
        impl $walk for Function {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match &$($m)? self.args {
                    FunctionArguments::None => {}
                    FunctionArguments::Subquery(query) => query.$visit(v)?,
                    FunctionArguments::List(list) => {
                        list.args.$visit(v)?;
                        list.clauses.$visit(v)?;
                    }
                }
                self.over.$visit(v)?;
                self.within_group.$visit(v)?;
                if let Some(keep) = &$($m)? self.keep {
                    keep.order_by.$visit(v)?;
                }
                Flow::Continue(())
            }
        }
        impl $walk for FunctionArg {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match self {
                    FunctionArg::Unnamed(expr) => expr.$visit(v),
                    FunctionArg::Named { name, arg, .. } => {
                        name.$visit(v)?;
                        arg.$visit(v)
                    }
                    FunctionArg::Wildcard | FunctionArg::QualifiedWildcard(_) => {
                        Flow::Continue(())
                    }
                }
            }
        }
        impl $walk for FunctionArgumentClause {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match self {
                    FunctionArgumentClause::OrderBy(keys) => keys.$visit(v),
                    FunctionArgumentClause::Separator(value) => value.$visit(v),
                    FunctionArgumentClause::OnOverflow(ListAggOnOverflow::Truncate {
                        filler,
                        ..
                    }) => filler.$visit(v),
                    FunctionArgumentClause::OnOverflow(ListAggOnOverflow::Error)
                    | FunctionArgumentClause::JsonNull { .. } => Flow::Continue(()),
                    FunctionArgumentClause::Json(clauses) => {
                        clauses.on_empty.$visit(v)?;
                        clauses.on_error.$visit(v)
                    }
                }
            }
        }
        impl $walk for JsonResponse {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match self {
                    JsonResponse::Default(expr) => expr.$visit(v),
                    _ => Flow::Continue(()),
                }
            }
        }
        impl $walk for WindowType {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                let spec = match self {
                    WindowType::WindowSpec(spec) => spec,
                    WindowType::NamedWindow(_) => return Flow::Continue(()),
                };
                spec.partition_by.$visit(v)?;
                spec.order_by.$visit(v)?;
                if let Some(frame) = &$($m)? spec.window_frame {
                    frame.start_bound.$visit(v)?;
                    frame.end_bound.$visit(v)?;
                }
                Flow::Continue(())
            }
        }
        impl $walk for WindowFrameBound {
            fn $visit(&$($m)? self, v: &mut dyn $visitor) -> Flow {
                match self {
                    WindowFrameBound::CurrentRow => Flow::Continue(()),
                    WindowFrameBound::Preceding(rows) | WindowFrameBound::Following(rows) => {
                        rows.$visit(v)
                    }
                }
            }
        }
    };
}

macro_rules! relation {
    ($v:ident, $name:expr) => {{
        let name = $name;
        $v.pre_visit_relation(name)?;
        $v.post_visit_relation(name)?;
    }};
}

walks!(Visit visit Visitor);
walks!(VisitMut visit_mut VisitorMut mut);

/// Call `f` with every expression, each before its children.
pub fn visit_expressions<T: Visit + ?Sized, B>(
    tree: &T,
    mut f: impl FnMut(&Expr) -> ControlFlow<B>,
) -> ControlFlow<B> {
    struct Expressions<F>(F);
    impl<F: FnMut(&Expr) -> Flow> Visitor for Expressions<F> {
        fn pre_visit_expr(&mut self, expr: &Expr) -> Flow {
            (self.0)(expr)
        }
    }
    let mut result = ControlFlow::Continue(());
    let _ = tree.visit(&mut Expressions(|expr: &Expr| {
        result = f(expr);
        if result.is_break() {
            Flow::Break(())
        } else {
            Flow::Continue(())
        }
    }));
    result
}

/// Call `f` with every expression, each after its children, so that what it
/// puts in place of one is not visited again.
pub fn visit_expressions_mut<T: VisitMut + ?Sized>(
    tree: &mut T,
    f: impl FnMut(&mut Expr) -> ControlFlow<()>,
) -> ControlFlow<()> {
    struct Expressions<F>(F);
    impl<F: FnMut(&mut Expr) -> Flow> VisitorMut for Expressions<F> {
        fn post_visit_expr(&mut self, expr: &mut Expr) -> Flow {
            (self.0)(expr)
        }
    }
    tree.visit_mut(&mut Expressions(f))
}

/// Call `f` with the name of every table or view that is read or changed.
pub fn visit_relations<T: Visit + ?Sized>(
    tree: &T,
    f: impl FnMut(&ObjectName) -> ControlFlow<()>,
) -> ControlFlow<()> {
    struct Relations<F>(F);
    impl<F: FnMut(&ObjectName) -> Flow> Visitor for Relations<F> {
        fn pre_visit_relation(&mut self, relation: &ObjectName) -> Flow {
            (self.0)(relation)
        }
    }
    tree.visit(&mut Relations(f))
}

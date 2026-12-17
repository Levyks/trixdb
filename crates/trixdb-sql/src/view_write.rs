//! Writes to a view: `INSTEAD OF` triggers for Oracle and updatable
//! single-table views for MySQL, with `WITH CHECK OPTION` validation.

use std::ops::ControlFlow;
use std::sync::Arc;

use sqlparser::ast::{
    AssignmentTarget, FromTable, GroupByExpr, Insert, ObjectName, Query, Select, SelectItem,
    SelectItemQualifiedWildcardKind, SetExpr, Statement as Ast, TableFactor, TableObject,
    TableWithJoins, Update, WildcardAdditionalOptions, visit_expressions,
};
use trixdb_catalog::{CatalogState, TableDef, ViewCheckOption, ViewDef};
use trixdb_compiler_port::dml::{ViewRow, ViewRowSource, ViewWrite, insert_arity_error};
use trixdb_compiler_port::{BindLayout, CompileInput, QueryContext, TriggerEvent};
use trixdb_core::{DbError, Dialect, Row, Value};
use trixdb_frontend_support::CatalogScope as _;
use trixdb_frontend_support::expr_bind::Binder;
use trixdb_ir::Scope;
use trixdb_ir::expr::{BoundExpr, ExprKind, map_bound_children};
use trixdb_rowstore::values::coerce_column;

use crate::dialect::{BindConfig, BindConfigExt as _};
use crate::frontend_compiler::ReadContext;
use crate::names;
use crate::parser::ParsedStatement;
use crate::subquery_runner::SqlSourceQuery;

/// What a MySQL write through a view targets. `INSTEAD OF` triggers carry out
/// a view write themselves; otherwise MySQL lowers an updatable view write to
/// its one base table.
pub(crate) enum ViewWriteLower {
    InsteadOf(ViewWrite),
    Updatable { schema: String, name: String },
}

/// The event of a MySQL view DML statement, for its error wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewDmlEvent {
    Insert,
    Update,
    Delete,
}

/// A MySQL view chain bound to its one base table. Every expression is bound
/// to the base table's full row image (hidden columns keep their table slots).
#[derive(Clone)]
pub(crate) struct BoundViewDml {
    pub view: Arc<ViewDef>,
    pub table: Arc<TableDef>,
    /// Outer view projection expressions over the base row.
    pub projections: Vec<BoundExpr>,
    /// Outer view column -> base table column, when the column is a direct
    /// reference and so insertable/updatable.
    pub direct: Vec<Option<usize>>,
    /// Every underlying view `WHERE` predicate over the base row.
    pub visible_predicates: Vec<BoundExpr>,
    /// `WITH CHECK OPTION` predicates over the base row for the target view.
    pub check_predicates: Vec<BoundExpr>,
    /// Qualified target view name for `CHECK OPTION failed '...'`.
    pub display: String,
    /// Binding depended on an execution value and cannot be cached.
    pub uncacheable: bool,
}

impl BoundViewDml {
    /// Rewrite an expression bound against the outer view's columns onto the
    /// base table row image.
    pub fn compose_expr(&self, expr: BoundExpr) -> Result<BoundExpr, DbError> {
        substitute_columns(expr, &self.projections)
    }

    /// The error MySQL raises when an INSERT cannot write this view/column.
    pub fn non_insertable(&self) -> DbError {
        DbError::Mysql {
            code: 1471,
            message: format!(
                "The target table '{}' of the INSERT is not insertable-into",
                self.display
            ),
        }
    }

    /// The error MySQL raises when UPDATE/DELETE cannot write this view/column.
    pub fn non_updatable(&self, event: ViewDmlEvent) -> DbError {
        let action = match event {
            ViewDmlEvent::Insert => "INSERT",
            ViewDmlEvent::Update => "UPDATE",
            ViewDmlEvent::Delete => "DELETE",
        };
        DbError::Mysql {
            code: 1288,
            message: format!(
                "The target table '{}' of the {} is not updatable",
                self.display, action
            ),
        }
    }
}

#[derive(Clone)]
struct LayerMeta {
    check_option: ViewCheckOption,
    predicate: Option<BoundExpr>,
}

struct ResolvedLayer {
    view: Arc<ViewDef>,
    table: Arc<TableDef>,
    projections: Vec<BoundExpr>,
    direct: Vec<Option<usize>>,
    /// This view followed by its underlying views, outermost first.
    chain: Vec<LayerMeta>,
    uncacheable: bool,
}

enum ViewSource {
    Base {
        table: Arc<TableDef>,
        scope: Scope,
        qualifier: String,
    },
    View {
        inner: Box<ResolvedLayer>,
        scope: Scope,
        qualifier: String,
    },
}

impl ViewSource {
    fn scope(&self) -> &Scope {
        match self {
            Self::Base { scope, .. } | Self::View { scope, .. } => scope,
        }
    }

    fn qualifier(&self) -> &str {
        match self {
            Self::Base { qualifier, .. } | Self::View { qualifier, .. } => qualifier,
        }
    }

    fn compose(&self, bound: BoundExpr) -> Result<BoundExpr, DbError> {
        match self {
            Self::Base { .. } => Ok(bound),
            Self::View { inner, .. } => substitute_columns(bound, &inner.projections),
        }
    }

    fn expand(
        &self,
        out: &mut Vec<BoundExpr>,
        wanted: Option<&str>,
        view: &ViewDef,
        event: ViewDmlEvent,
    ) -> Result<(), DbError> {
        if let Some(wanted) = wanted
            && !self.qualifier().eq_ignore_ascii_case(wanted)
        {
            return Err(non_updatable(view, event));
        }
        match self {
            Self::Base { table, .. } => {
                for (index, column) in table.columns.iter().enumerate() {
                    if column.hidden || column.invisible {
                        continue;
                    }
                    out.push(BoundExpr::column(
                        index,
                        column.data_type.clone(),
                        column.declared.clone(),
                    ));
                }
            }
            Self::View { inner, .. } => {
                for (projection, column) in
                    inner.projections.iter().zip(inner.view.columns.iter())
                {
                    if !column.hidden {
                        out.push(projection.clone());
                    }
                }
            }
        }
        Ok(())
    }
}

/// Resolve and bind the defining query chain of a MySQL view for DML. Each
/// view must be a single-table SELECT; expressions are composed onto the base
/// table row so the engine can apply old-row filters and new-row checks once.
pub(crate) fn resolve_updatable_view(
    catalog: &CatalogState,
    config: &dyn BindConfig,
    schema: &str,
    name: &str,
    event: ViewDmlEvent,
    defer: bool,
) -> Result<BoundViewDml, DbError> {
    let view = catalog
        .view(schema, name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?;
    let mut path = Vec::new();
    let resolved = resolve_layer(catalog, config, view, event, defer, &mut path, 0)?;
    let display = format!(
        "{}.{}",
        resolved.view.schema.to_lowercase(),
        resolved.view.display_spelling()
    );
    let visible_predicates = resolved
        .chain
        .iter()
        .filter_map(|layer| layer.predicate.clone())
        .collect();
    let check_predicates = check_predicates(&resolved.chain);
    Ok(BoundViewDml {
        view: resolved.view,
        table: resolved.table,
        projections: resolved.projections,
        direct: resolved.direct,
        visible_predicates,
        check_predicates,
        display,
        uncacheable: resolved.uncacheable,
    })
}

fn resolve_layer(
    catalog: &CatalogState,
    config: &dyn BindConfig,
    view: Arc<ViewDef>,
    event: ViewDmlEvent,
    defer: bool,
    path: &mut Vec<(String, String)>,
    depth: usize,
) -> Result<ResolvedLayer, DbError> {
    let key = (view.schema.clone(), view.name.clone());
    if path.contains(&key) || depth > 32 {
        return Err(DbError::InvalidObject(format!(
            "recursive view reference {}",
            view.qualified_name()
        )));
    }
    if view.algorithm == trixdb_catalog::ViewAlgorithm::TempTable {
        return Err(non_updatable(&view, event));
    }
    let parsed = crate::parser::view_statement(catalog, &view)?;
    let Ast::Query(query) = &parsed.statement else {
        return Err(non_updatable(&view, event));
    };
    let Some((source_name, alias, select)) = updatable_select(query) else {
        return Err(non_updatable(&view, event));
    };
    path.push(key);
    let result = resolve_layer_source(
        catalog,
        config,
        &view,
        event,
        defer,
        path,
        depth,
        source_name,
        alias,
        select,
    );
    path.pop();
    result
}

/// The single base-table relation and SELECT block of an updatable view
/// definition, or `None` when the query uses a construct MySQL does not allow
/// in an updatable view.
fn updatable_select(
    query: &Query,
) -> Option<(&ObjectName, Option<&sqlparser::ast::TableAlias>, &Select)> {
    if query.with.is_some() {
        return None;
    }
    if query.limit_clause.is_some() || query.fetch.is_some() {
        return None;
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    if select.distinct.is_some()
        || select.top.is_some()
        || select.into.is_some()
        || select.prewhere.is_some()
        || !select.connect_by.is_empty()
        || select.having.is_some()
        || !select.named_window.is_empty()
        || select.qualify.is_some()
        || !select.lateral_views.is_empty()
        || !select.cluster_by.is_empty()
        || !select.distribute_by.is_empty()
        || !select.sort_by.is_empty()
        || select.value_table_mode.is_some()
        || select.exclude.is_some()
    {
        return None;
    }
    match &select.group_by {
        GroupByExpr::Expressions(exprs, modifiers) if exprs.is_empty() && modifiers.is_empty() => {}
        _ => return None,
    }
    if select.from.len() != 1 || !select.from[0].joins.is_empty() {
        return None;
    }
    let TableFactor::Table {
        name,
        alias,
        args,
        with_hints,
        partitions,
        index_hints,
        ..
    } = &select.from[0].relation
    else {
        return None;
    };
    if args.is_some() || !with_hints.is_empty() || !partitions.is_empty() || !index_hints.is_empty()
    {
        return None;
    }
    Some((name, alias.as_ref(), select))
}

#[allow(clippy::too_many_arguments)]
fn resolve_layer_source(
    catalog: &CatalogState,
    caller: &dyn BindConfig,
    view: &Arc<ViewDef>,
    event: ViewDmlEvent,
    defer: bool,
    path: &mut Vec<(String, String)>,
    depth: usize,
    source_name: &ObjectName,
    alias: Option<&sqlparser::ast::TableAlias>,
    select: &Select,
) -> Result<ResolvedLayer, DbError> {
    let view_config = caller.view_binding(&view.creation);
    let parts = view_config.object_name_parts(source_name)?;
    let (written_schema, written_name) = view_config.resolve_schema_name(&parts);
    let (schema, name) = catalog.resolve_object_name(&written_schema, &written_name);
    let qualifier = match alias {
        Some(alias) => view_config.frontend().normalize_ident(&alias.name),
        None => written_name.clone(),
    };
    let frontend_config = view_config.as_ref();
    let layout = BindLayout::empty();
    let mut binder = Binder::new(
        &[],
        frontend_config,
        frontend_config.frontend(),
        layout,
    );
    binder.defer_binds = defer;
    binder.capture_bind_slots = defer;

    let (source, table) = if let Some(table) = catalog.table(&schema, &name) {
        let scope = table.scope(Some(qualifier.clone()));
        (
            ViewSource::Base {
                table: Arc::clone(&table),
                scope,
                qualifier: qualifier.clone(),
            },
            table,
        )
    } else if let Some(inner_view) = catalog.view(&schema, &name) {
        let inner = resolve_layer(
            catalog,
            caller,
            inner_view,
            event,
            defer,
            path,
            depth + 1,
        )?;
        let scope = inner.view.scope(Some(qualifier.clone()));
        if scope.columns.len() != inner.projections.len() {
            return Err(DbError::Internal(
                "view projection width differs from column list".into(),
            ));
        }
        let table = Arc::clone(&inner.table);
        (
            ViewSource::View {
                inner: Box::new(inner),
                scope,
                qualifier,
            },
            table,
        )
    } else {
        return Err(DbError::TableNotFound(format!("{schema}.{name}")));
    };

    let mut projections: Vec<BoundExpr> = Vec::with_capacity(view.columns.len());
    {
        let scope = source.scope();
        for item in &select.projection {
            match item {
                SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                    reject_non_updatable_expr(expr, view, event)?;
                    let bound = binder.bind(expr, scope)?;
                    let bound = source.compose(bound)?;
                    projections.push(bound);
                }
                SelectItem::Wildcard(options) => {
                    reject_wildcard_options(options, view, event)?;
                    source.expand(&mut projections, None, view, event)?;
                }
                SelectItem::QualifiedWildcard(kind, options) => {
                    reject_wildcard_options(options, view, event)?;
                    let wanted = match kind {
                        SelectItemQualifiedWildcardKind::ObjectName(name) => {
                            let parts = frontend_config.object_name_parts(name)?;
                            parts.last().cloned()
                        }
                        SelectItemQualifiedWildcardKind::Expr(_) => None,
                    };
                    source.expand(&mut projections, wanted.as_deref(), view, event)?;
                }
                SelectItem::ExprWithAliases { .. } => {
                    return Err(non_updatable(view, event));
                }
            }
        }
    }
    if projections.len() != view.columns.len() {
        return Err(DbError::InvalidObject(format!(
            "view {} columns do not match its defining query",
            view.qualified_name()
        )));
    }
    let direct: Vec<Option<usize>> = projections
        .iter()
        .map(|expr| match expr.node() {
            ExprKind::Column { index, .. }
                if *index < table.columns.len() && !table.columns[*index].hidden =>
            {
                Some(*index)
            }
            _ => None,
        })
        .collect();
    let predicate = match &select.selection {
        None => None,
        Some(selection) => {
            reject_non_updatable_expr(selection, view, event)?;
            let bound = binder.bind(selection, source.scope())?;
            Some(source.compose(bound)?)
        }
    };
    let (inner_chain, inner_uncacheable) = match &source {
        ViewSource::Base { .. } => (Vec::new(), false),
        ViewSource::View { inner, .. } => (inner.chain.clone(), inner.uncacheable),
    };
    let mut chain = Vec::with_capacity(inner_chain.len() + 1);
    chain.push(LayerMeta {
        check_option: view.check_option,
        predicate: predicate.clone(),
    });
    chain.extend(inner_chain);
    Ok(ResolvedLayer {
        view: Arc::clone(view),
        table,
        projections,
        direct,
        chain,
        uncacheable: binder.template_uncacheable || inner_uncacheable,
    })
}

fn reject_wildcard_options(
    options: &WildcardAdditionalOptions,
    view: &ViewDef,
    event: ViewDmlEvent,
) -> Result<(), DbError> {
    let WildcardAdditionalOptions {
        opt_ilike,
        opt_exclude,
        opt_except,
        opt_replace,
        opt_rename,
        opt_alias,
        ..
    } = options;
    if opt_ilike.is_some()
        || opt_exclude.is_some()
        || opt_except.is_some()
        || opt_replace.is_some()
        || opt_rename.is_some()
        || opt_alias.is_some()
    {
        return Err(non_updatable(view, event));
    }
    Ok(())
}

fn reject_non_updatable_expr(
    expr: &sqlparser::ast::Expr,
    view: &ViewDef,
    event: ViewDmlEvent,
) -> Result<(), DbError> {
    let rejected = visit_expressions(expr, |node| match node {
        sqlparser::ast::Expr::Subquery(_)
        | sqlparser::ast::Expr::Exists { .. }
        | sqlparser::ast::Expr::InSubquery { .. } => ControlFlow::Break(()),
        sqlparser::ast::Expr::Function(function)
            if function.over.is_some()
                || is_aggregate_function(&function.name.to_string()) =>
        {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(()),
    });
    if rejected.is_break() {
        return Err(non_updatable(view, event));
    }
    Ok(())
}

fn is_aggregate_function(name: &str) -> bool {
    let name = name.rsplit('.').next().unwrap_or(name);
    name.eq_ignore_ascii_case("COUNT")
        || name.eq_ignore_ascii_case("SUM")
        || name.eq_ignore_ascii_case("AVG")
        || name.eq_ignore_ascii_case("MIN")
        || name.eq_ignore_ascii_case("MAX")
        || name.eq_ignore_ascii_case("GROUP_CONCAT")
        || name.eq_ignore_ascii_case("STD")
        || name.eq_ignore_ascii_case("STDDEV")
        || name.eq_ignore_ascii_case("STDDEV_POP")
        || name.eq_ignore_ascii_case("STDDEV_SAMP")
        || name.eq_ignore_ascii_case("VARIANCE")
        || name.eq_ignore_ascii_case("VAR_POP")
        || name.eq_ignore_ascii_case("VAR_SAMP")
        || name.eq_ignore_ascii_case("JSON_ARRAYAGG")
        || name.eq_ignore_ascii_case("JSON_OBJECTAGG")
        || name.eq_ignore_ascii_case("BIT_AND")
        || name.eq_ignore_ascii_case("BIT_OR")
        || name.eq_ignore_ascii_case("BIT_XOR")
}

fn non_updatable(view: &ViewDef, event: ViewDmlEvent) -> DbError {
    let action = match event {
        ViewDmlEvent::Insert => "INSERT",
        ViewDmlEvent::Update => "UPDATE",
        ViewDmlEvent::Delete => "DELETE",
    };
    let display = format!(
        "{}.{}",
        view.schema.to_lowercase(),
        view.display_spelling()
    );
    if event == ViewDmlEvent::Insert {
        DbError::Mysql {
            code: 1471,
            message: format!(
                "The target table '{}' of the INSERT is not insertable-into",
                display
            ),
        }
    } else {
        DbError::Mysql {
            code: 1288,
            message: format!(
                "The target table '{}' of the {} is not updatable",
                display, action
            ),
        }
    }
}

fn substitute_columns(expr: BoundExpr, mapping: &[BoundExpr]) -> Result<BoundExpr, DbError> {
    match expr.node() {
        ExprKind::Column { index, .. } => mapping
            .get(*index)
            .cloned()
            .ok_or_else(|| DbError::Internal("view column index out of range".into())),
        _ => map_bound_children(&expr, |child| {
            substitute_columns(child.to_expr(), mapping)
        }),
    }
}

fn check_predicates(chain: &[LayerMeta]) -> Vec<BoundExpr> {
    fn walk(chain: &[LayerMeta], at: usize, forced: bool, out: &mut Vec<BoundExpr>) {
        let Some(layer) = chain.get(at) else {
            return;
        };
        let effective = if forced {
            ViewCheckOption::Cascaded
        } else {
            layer.check_option
        };
        match effective {
            ViewCheckOption::None => walk(chain, at + 1, false, out),
            ViewCheckOption::Local => {
                if let Some(predicate) = &layer.predicate {
                    out.push(predicate.clone());
                }
                walk(chain, at + 1, false, out);
            }
            ViewCheckOption::Cascaded => {
                if let Some(predicate) = &layer.predicate {
                    out.push(predicate.clone());
                }
                walk(chain, at + 1, true, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(chain, 0, false, &mut out);
    out
}

/// The trigger-run write `parsed` is; `None` when its target is not a view
/// handling the statement.
pub(crate) fn lower(
    parsed: &Arc<ParsedStatement>,
    input: &CompileInput<'_>,
) -> Result<Option<ViewWriteLower>, DbError> {
    let (target, event, returning) = match &parsed.statement {
        Ast::Insert(insert) => {
            let TableObject::TableName(name) = &insert.table else {
                return Ok(None);
            };
            (name, TriggerEvent::Insert, insert.returning.is_some())
        }
        Ast::Update(update) => match table_name(&update.table) {
            Some(name) => (name, TriggerEvent::Update, update.returning.is_some()),
            None => return Ok(None),
        },
        Ast::Delete(delete) => {
            let (FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables)) =
                &delete.from;
            match tables.as_slice() {
                [table] => match table_name(table) {
                    Some(name) => (name, TriggerEvent::Delete, delete.returning.is_some()),
                    None => return Ok(None),
                },
                _ => return Ok(None),
            }
        }
        _ => return Ok(None),
    };
    let (schema, name) = names::resolved(target, input.config, input.catalog)?;
    let Some(view) = input.catalog.view(&schema, &name) else {
        return Ok(None);
    };
    let triggers = &crate::stored::SqlTriggerCompiler;
    let replaced = trixdb_engine::trigger::triggers_on(input.catalog, triggers, &schema, &name)
        .iter()
        .filter_map(|unit| trixdb_engine::trigger::header(unit, triggers).ok())
        .any(|header| header.replaces(event));
    if !replaced {
        if input.config.dialect() == Dialect::MySql {
            return Ok(Some(ViewWriteLower::Updatable { schema, name }));
        }
        return Ok(None);
    }
    if returning {
        return Err(DbError::Unsupported(format!(
            "RETURNING from an {} of a view",
            event.as_str()
        )));
    }
    let source: Arc<dyn ViewRowSource> = match &parsed.statement {
        Ast::Insert(insert) => Arc::new(Inserted::new(parsed, insert, view, input.config)?),
        Ast::Update(update) => Arc::new(Matched::update(update, view, input.config)?),
        Ast::Delete(delete) => {
            let (FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables)) =
                &delete.from;
            Arc::new(Matched {
                query: SqlSourceQuery::new(
                    matched_rows(
                        &tables[0],
                        delete.selection.as_ref(),
                        Vec::new(),
                        input.config,
                    )?,
                    input.config,
                ),
                view,
                assigned: None,
            })
        }
        _ => return Ok(None),
    };
    Ok(Some(ViewWriteLower::InsteadOf(ViewWrite {
        schema,
        name,
        event,
        source,
    })))
}

fn table_name(table: &TableWithJoins) -> Option<&ObjectName> {
    match &table.relation {
        TableFactor::Table { name, .. } if table.joins.is_empty() => Some(name),
        _ => None,
    }
}

/// `SELECT *, assigned... FROM target WHERE selection` as a syntax tree, so the
/// rows a statement names are found the way any query finds them.
fn matched_rows(
    target: &TableWithJoins,
    selection: Option<&sqlparser::ast::Expr>,
    assigned: Vec<SelectItem>,
    config: &dyn BindConfig,
) -> Result<Query, DbError> {
    let mut query = config.frontend().parse_select_query("SELECT * FROM DUAL")?;
    let Some(select) = select_of(&mut query) else {
        return Err(DbError::Internal("a view scan is not a SELECT".into()));
    };
    select.projection.extend(assigned);
    select.from = vec![target.clone()];
    select.selection = selection.cloned();
    Ok(query)
}

fn select_of(query: &mut Query) -> Option<&mut Select> {
    match query.body.as_mut() {
        SetExpr::Select(select) => Some(select),
        _ => None,
    }
}

/// The rows an `UPDATE` or `DELETE` matches.
struct Matched {
    query: SqlSourceQuery,
    view: Arc<ViewDef>,
    /// The view column each value after the view's own columns is assigned to;
    /// `None` for a `DELETE`.
    assigned: Option<Vec<usize>>,
}

impl Matched {
    fn update(
        update: &Update,
        view: Arc<ViewDef>,
        config: &dyn BindConfig,
    ) -> Result<Self, DbError> {
        let mut assigned = Vec::with_capacity(update.assignments.len());
        let mut values = Vec::with_capacity(update.assignments.len());
        for assignment in &update.assignments {
            let AssignmentTarget::ColumnName(target) = &assignment.target else {
                return Err(DbError::Unsupported(
                    "tuple UPDATE assignments are not supported".into(),
                ));
            };
            assigned.push(view_column(&view, target, config)?);
            values.push(SelectItem::UnnamedExpr(assignment.value.clone()));
        }
        Ok(Self {
            query: SqlSourceQuery::new(
                matched_rows(&update.table, update.selection.as_ref(), values, config)?,
                config,
            ),
            view,
            assigned: Some(assigned),
        })
    }
}

fn view_column(
    view: &ViewDef,
    name: &ObjectName,
    config: &dyn BindConfig,
) -> Result<usize, DbError> {
    let wanted = config.object_name_parts(name)?.pop().unwrap_or_default();
    view.columns
        .iter()
        .position(|column| column.name == wanted)
        .ok_or(DbError::ColumnNotFound(wanted))
}

impl ViewRowSource for Matched {
    fn rows(&self, ctx: &QueryContext<'_>) -> Result<Vec<ViewRow>, DbError> {
        let width = self.view.columns.len();
        let assigned = self.assigned.as_deref().unwrap_or_default();
        self.query
            .rows(&ReadContext::of_query(ctx))?
            .into_iter()
            .map(|row| {
                let mut old = row.values;
                if old.len() != width + assigned.len() {
                    return Err(DbError::Internal("view row width mismatch".into()));
                }
                let values = old.split_off(width);
                let new = if self.assigned.is_some() {
                    let mut new = old.clone();
                    for (column, value) in assigned.iter().zip(values) {
                        new[*column] = coerce_column(
                            value,
                            &self.view.columns[*column],
                            ctx.slots.and_then(|slots| slots.env.as_deref()),
                        )?;
                    }
                    Some(new)
                } else {
                    None
                };
                Ok(ViewRow {
                    old: Some(old),
                    new,
                })
            })
            .collect()
    }
}

/// The rows an `INSERT` supplies.
struct Inserted {
    view: Arc<ViewDef>,
    /// The view column each supplied value belongs to.
    targets: Vec<usize>,
    source: InsertRows,
}

enum InsertRows {
    /// A `VALUES` list, read from the statement.
    Values(Arc<ParsedStatement>),
    Query(Box<SqlSourceQuery>),
}

impl Inserted {
    fn new(
        parsed: &Arc<ParsedStatement>,
        insert: &Insert,
        view: Arc<ViewDef>,
        config: &dyn BindConfig,
    ) -> Result<Self, DbError> {
        let targets = if insert.columns.is_empty() {
            (0..view.columns.len()).collect()
        } else {
            insert
                .columns
                .iter()
                .map(|name| view_column(&view, name, config))
                .collect::<Result<_, _>>()?
        };
        let source = match &insert.source {
            None => {
                return Err(DbError::Unsupported(
                    "INSERT ... DEFAULT VALUES into a view".into(),
                ));
            }
            Some(source) if matches!(source.body.as_ref(), SetExpr::Values(_)) => {
                InsertRows::Values(Arc::clone(parsed))
            }
            Some(source) => {
                InsertRows::Query(Box::new(SqlSourceQuery::new((**source).clone(), config)))
            }
        };
        Ok(Self {
            view,
            targets,
            source,
        })
    }

    fn supplied(&self, ctx: &QueryContext<'_>) -> Result<Vec<Vec<Value>>, DbError> {
        let parsed = match &self.source {
            InsertRows::Query(query) => {
                let rows = query.rows(&ReadContext::of_query(ctx))?;
                return Ok(rows.into_iter().map(|row| row.values).collect());
            }
            InsertRows::Values(parsed) => parsed,
        };
        let Ast::Insert(insert) = &parsed.statement else {
            return Ok(Vec::new());
        };
        let Some(SetExpr::Values(values)) = insert.source.as_ref().map(|source| &*source.body)
        else {
            return Ok(Vec::new());
        };
        let mut binder = Binder::new(ctx.binds, ctx.config, ctx.config.frontend(), ctx.layout);
        let empty = Row::new(Vec::new());
        values
            .rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|expr| binder.bind(expr, &Scope::default())?.eval(&empty))
                    .collect()
            })
            .collect()
    }
}

impl ViewRowSource for Inserted {
    fn rows(&self, ctx: &QueryContext<'_>) -> Result<Vec<ViewRow>, DbError> {
        self.supplied(ctx)?
            .into_iter()
            .map(|values| {
                if values.len() != self.targets.len() {
                    return Err(insert_arity_error(values.len(), self.targets.len()));
                }
                let mut new = vec![Value::Null; self.view.columns.len()];
                for (column, value) in self.targets.iter().zip(values) {
                    new[*column] = coerce_column(
                        value,
                        &self.view.columns[*column],
                        ctx.slots.and_then(|slots| slots.env.as_deref()),
                    )?;
                }
                Ok(ViewRow {
                    old: None,
                    new: Some(new),
                })
            })
            .collect()
    }
}

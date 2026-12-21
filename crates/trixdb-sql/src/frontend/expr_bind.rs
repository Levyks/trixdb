//! AST-to-BoundExpr binding, parameter/sequence/subquery capture, and dialect normalization.

use crate::frontend::walk;
use sqlparser::ast::{
    BinaryOperator, CaseWhen, CastKind, CeilFloorKind, DataType as AstDataType, DateTimeField,
    Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Ident, OrderByExpr, TrimWhereField,
    Value as AstValue,
};
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};
use trixdb_core::{DataType, DbError, Value, WindowFrameFault};

use trixdb_catalog::{CatalogState, DefinitionKey, TableDef};
use trixdb_core::Dialect;
use trixdb_core::datetime::{
    local_micros, now_micros, parse_interval_ds, parse_interval_ym, parse_timestamp,
    parse_timestamp_tz,
};
use trixdb_ir::value::{coerce_value, hex_decode};

use crate::frontend::lower::{LowerHost, SessionValue};
use trixdb_ir::expr::{
    AggregateFunc, AggregateSpec, BoundExpr, Builtin, ExprKind, ExtractField, FrameBound,
    FrameUnits, ScalarFunc, SequenceOp, TrimSide, WindowFrame, WindowFunc, WindowOrderKey,
    WindowSpec, normalize_literal, shift_bound_columns, typed_bind, value_to_i64,
};
use trixdb_ir::{BinaryOp, Scope, ScopeColumn, UnaryOp};

/// Operations a SQL frontend performs while binding or lowering SQL syntax.
/// The engine's closed frontend dispatch implements this; frontend-support
/// owns the shared the expression binder and the traits that consume it.
pub trait FrontendOps: Send + Sync {
    fn grammar(&self) -> &'static dyn sqlparser::dialect::Dialect;
    fn semantics(&self) -> trixdb_ir::dialect::DialectSemantics;
    fn diagnose(&self, fault: &trixdb_core::Fault) -> trixdb_core::Diagnostic;
    fn normalize_ident(&self, ident: &Ident) -> String;
    fn fold_unquoted(&self, name: &str) -> String;
    fn object_name_parts(&self, name: &sqlparser::ast::ObjectName) -> Result<Vec<String>, DbError>;
    fn resolve_schema_name(&self, parts: &[String], default_schema: &str) -> (String, String);
    fn parse_select_query(&self, sql: &str) -> Result<sqlparser::ast::Query, DbError>;
    fn parse_scalar_expression(&self, sql: &str) -> Result<Expr, DbError>;
    fn builtin(&self, name: &str) -> Option<trixdb_ir::expr::BuiltinDef>;
    fn is_system_value(&self, name: &str) -> bool;
    fn lower_identifier(
        &self,
        host: &mut dyn LowerHost,
        name: &str,
        scope: &Scope,
    ) -> Result<Option<BoundExpr>, DbError>;
    fn lower_expression(
        &self,
        host: &mut dyn LowerHost,
        expr: &Expr,
        scope: &Scope,
    ) -> Result<Option<BoundExpr>, DbError>;
    fn lower_ordered_aggregate(
        &self,
        host: &mut dyn LowerHost,
        function: &sqlparser::ast::Function,
        name: &str,
        scope: &Scope,
    ) -> Result<AggregateSpec, DbError>;
    /// A bound node with its operands converted the way the frontend's
    /// operators and functions require.
    fn complete(&self, _host: &dyn LowerHost, expr: BoundExpr) -> Result<BoundExpr, DbError> {
        Ok(expr)
    }
    /// The type a projected expression is described as. Dialect result rules
    /// (Oracle fixed-length CHAR expressions) refine the shared expression
    /// type without changing evaluation domains.
    fn result_type(&self, expr: &BoundExpr) -> DataType {
        expr.data_type()
    }
    /// A bound value read as the frontend describes variables: Oracle binds
    /// are character variables even when their text is a string literal value.
    fn bind_value(&self, value: Value, declared: Option<&DataType>) -> BoundExpr {
        typed_bind(value, declared)
    }
    fn lower_query<'a>(
        &self,
        query: &'a sqlparser::ast::Query,
        shapes: &dyn crate::frontend::lower::RelationShapes,
    ) -> Result<std::borrow::Cow<'a, sqlparser::ast::Query>, DbError>;
    fn lower_table_factor(
        &self,
        factor: &sqlparser::ast::TableFactor,
        shapes: &dyn crate::frontend::lower::RelationShapes,
    ) -> Result<Option<sqlparser::ast::TableFactor>, DbError>;
    fn lower_column(
        &self,
        column: &sqlparser::ast::ColumnDef,
        hints: Option<&crate::frontend::ddl::OracleCreateHints>,
    ) -> Result<crate::frontend::ddl::ColumnSpec, DbError>;
    fn lower_constraint(
        &self,
        constraint: &sqlparser::ast::TableConstraint,
    ) -> Result<crate::frontend::ddl::ConstraintSpec, DbError>;
    fn lower_change(
        &self,
        column: &Ident,
        data_type: Option<&AstDataType>,
        options: &[&sqlparser::ast::ColumnOption],
        default_on_null: bool,
    ) -> Result<crate::frontend::ddl::ColumnChange, DbError>;
    fn table_options(
        &self,
        options: &sqlparser::ast::CreateTableOptions,
    ) -> Result<trixdb_compiler_port::schema::TableOptions, DbError> {
        if matches!(options, sqlparser::ast::CreateTableOptions::None) {
            Ok(Default::default())
        } else {
            Err(DbError::Unsupported(format!(
                "table options `{options}` are not supported"
            )))
        }
    }
    fn temporal_arithmetic(
        &self,
        written: (&Expr, &Expr),
        op: &BinaryOperator,
        left: BoundExpr,
        right: BoundExpr,
    ) -> Result<BoundExpr, (BoundExpr, BoundExpr)>;
    fn is_ordered_aggregate(&self, name: &str) -> bool;
    fn expression_heading(&self, text: &str, layout: &crate::frontend::bind::BindLayout) -> String;
    fn is_nondeterministic_call(&self, name: &str) -> bool;
    fn virtual_relation(
        &self,
        parts: &[String],
    ) -> Option<Box<dyn trixdb_catalog::VirtualRelation>>;
    fn data_type(&self, ast: &AstDataType) -> Result<DataType, DbError>;
    fn split_statements(&self, sql: &str) -> Result<Vec<String>, DbError>;
    fn procedural_entry<'a>(&self, sql: &'a str) -> Option<crate::frontend::script::ProceduralEntry<'a>>;
    fn supports_account_statements(&self) -> bool;
    fn source_span(&self, sql: &str, error: &DbError) -> trixdb_core::Span;
    fn cached_expression(
        &self,
        catalog: &CatalogState,
        key: DefinitionKey,
        sql: &str,
    ) -> Result<Arc<Expr>, DbError>;
    fn expression_text(&self, source: &str, name: Option<&str>, expr: &Expr) -> String;
    fn view_query_text(&self, source: &str, query: &sqlparser::ast::Query) -> String;
}

/// The parser-free session binding contract, re-exported for SQL callers.
pub use trixdb_compiler_port::BindConfig;

/// What a bound column default was built from: its text and everything of the
/// caller's binding reads.
#[derive(PartialEq)]
struct DefaultSettings {
    sql: String,
    dialect: Dialect,
    schema: String,
    empty_string_as_null: bool,
    user: String,
    user_id: u64,
    date_format: Option<String>,
    timestamp_format: Option<String>,
    parameters: BTreeMap<String, String>,
    time_zone_minutes: i16,
    time_zone_region: Option<String>,
    /// The MySQL variables the text reads, with their typed values: they are
    /// folded into the bound form.
    variables: Vec<String>,
}

/// The current value of every MySQL user or system variable `expr` reads.
fn variable_values(
    expr: &Expr,
    config: &dyn BindConfig,
    frontend: &dyn FrontendOps,
) -> Result<Vec<String>, DbError> {
    let mut values = Vec::new();
    if !config.semantics().variables {
        return Ok(values);
    }
    let failed = walk::visit_expressions(expr, |node| {
        let Expr::Identifier(ident) = node else {
            return ControlFlow::Continue(());
        };
        if ident.quote_style.is_some() {
            return ControlFlow::Continue(());
        }
        let name = frontend.normalize_ident(ident);
        let value = if let Some(variable) = name.strip_prefix("@@") {
            match config.system_variable(variable) {
                Ok(value) => value,
                Err(error) => return ControlFlow::Break(error),
            }
        } else if let Some(variable) = name.strip_prefix('@') {
            config.user_variables().get(variable).0
        } else {
            return ControlFlow::Continue(());
        };
        values.push(format!("{name}={value:?}"));
        ControlFlow::Continue(())
    });
    match failed {
        ControlFlow::Break(error) => Err(error),
        ControlFlow::Continue(()) => Ok(values),
    }
}

/// Distinct caller settings one column default is kept bound for.
const MAX_DEFAULT_SETTINGS: usize = 16;

#[derive(Default)]
struct BoundDefaults(Mutex<Vec<(DefaultSettings, Arc<BoundExpr>)>>);

/// The default of one column bound under `config`, kept in the catalog under
/// the table's version and the caller settings (G13.B). Clock and identity
/// reads are left as runtime slots, which [`instantiate_default`] fills for
/// each statement, and MySQL variables are part of the key. A form that folds
/// any other session value is not kept.
///
/// The second value says whether nothing but the binding context decides the
/// form, so a compiled statement may keep it.
pub fn bound_default(
    catalog: &CatalogState,
    table: &TableDef,
    column: usize,
    sql: &str,
    config: &dyn BindConfig,
    frontend: &dyn FrontendOps,
) -> Result<(Arc<BoundExpr>, bool), DbError> {
    let version = table.definition_version;
    let parsed = frontend.cached_expression(
        catalog,
        DefinitionKey::Default {
            table: table.id,
            version,
            column,
        },
        sql,
    )?;
    let settings = DefaultSettings {
        variables: variable_values(&parsed, config, frontend)?,
        sql: sql.to_string(),
        dialect: config.dialect(),
        schema: config.schema().to_string(),
        empty_string_as_null: config.empty_string_as_null(),
        user: config.user().to_string(),
        user_id: config.user_id(),
        date_format: config.date_format().map(str::to_string),
        timestamp_format: config.timestamp_format().map(str::to_string),
        parameters: config.display_params().clone(),
        time_zone_minutes: config.time_zone_minutes(),
        time_zone_region: config.time_zone_region().map(str::to_string),
    };
    let key = DefinitionKey::BoundDefault {
        table: table.id,
        version,
        column,
    };
    let cache = catalog
        .definitions()
        .get_or_try_init(key, || Ok::<_, DbError>(BoundDefaults::default()))?;
    let reusable = settings.variables.is_empty();
    let stored = cache
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(known, _)| *known == settings)
        .map(|(_, bound)| Arc::clone(bound));
    if let Some(bound) = stored {
        return Ok((bound, reusable));
    }
    let (bound, independent) = bind_default_expr(&parsed, config, frontend)?;
    let bound = Arc::new(bound);
    if independent {
        let mut entries = cache.0.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() >= MAX_DEFAULT_SETTINGS {
            entries.clear();
        }
        entries.push((settings, Arc::clone(&bound)));
    }
    Ok((bound, independent && reusable))
}

/// A column default bound without a cache, for a definition that is not
/// published yet. The second value is as for [`bound_default`].
pub fn bind_default(
    sql: &str,
    config: &dyn BindConfig,
    frontend: &dyn FrontendOps,
) -> Result<(BoundExpr, bool), DbError> {
    bind_default_expr(&frontend.parse_scalar_expression(sql)?, config, frontend)
}

fn bind_default_expr(
    expr: &Expr,
    config: &dyn BindConfig,
    frontend: &dyn FrontendOps,
) -> Result<(BoundExpr, bool), DbError> {
    let mut binder = Binder::new(&[], config, frontend, crate::frontend::bind::BindLayout::empty());
    binder.allow_sequence_refs = true;
    binder.capture_bind_slots = true;
    binder.slot_definition_values = true;
    let bound = binder.bind(expr, &Scope::default())?;
    Ok((bound, !binder.template_uncacheable))
}

/// A bound default with the values of this statement: `clock` is its instant,
/// the rest comes from `config`, which is read only if the default needs it.
pub fn instantiate_default(
    expr: &BoundExpr,
    config: &dyn BindConfig,
    clock: i64,
    capture_frame: &dyn Fn() -> trixdb_ir::RuntimeSlotFrame,
) -> Result<BoundExpr, DbError> {
    fn fill(
        expr: BoundExpr,
        frame: &OnceCell<trixdb_ir::RuntimeSlotFrame>,
        config: &dyn BindConfig,
        clock: i64,
        capture_frame: &dyn Fn() -> trixdb_ir::RuntimeSlotFrame,
    ) -> Result<BoundExpr, DbError> {
        match expr.node() {
            ExprKind::RuntimeSlot { slot, .. } => {
                let frame = frame.get_or_init(|| {
                    let mut frame = capture_frame();
                    frame.clock_micros = clock;
                    frame.clock_offset_minutes = config.offset_at(clock);
                    frame
                });
                Ok(BoundExpr::literal(frame.resolve(slot)))
            }
            _ => trixdb_ir::expr::map_bound_children(&expr, |child| {
                fill(child.to_expr(), frame, config, clock, capture_frame)
            }),
        }
    }
    let filled = fill(expr.clone(), &OnceCell::new(), config, clock, capture_frame)?;
    if config.dialect() == Dialect::MySql && filled.needs_env() {
        Ok(filled.with_env(config.mysql_env_at(clock)))
    } else {
        Ok(filled)
    }
}

/// A scalar subquery captured during binding: the raw query AST plus the
/// column scope visible at the capture position. Correlated references
/// inside the subquery resolve against this scope when the subquery is
/// planned; per-row evaluation substitutes the row's own values.
#[derive(Debug, Clone)]
pub struct ScalarSubqueryCapture {
    pub query: Box<sqlparser::ast::Query>,
    pub outer_scope: Scope,
    /// EXISTS evaluation: row presence is the whole semantics, so per-row
    /// evaluation stops at the first row instead of raising the multi-row
    /// single-row-subquery error. Set when the capture comes from an
    /// `EXISTS` predicate whose projection was rewritten to a constant.
    pub first_row_only: bool,
    /// `IN` evaluation: every row of the single output column is wanted.
    pub list: bool,
}

/// A placeholder compared against something is read as its value alone: the
/// declared type matters for results, and a cast would hide the key from
/// access planning.
fn untype_compared_bind(ast: &Expr, bound: &mut BoundExpr) {
    let mut ast = ast;
    while let Expr::Nested(inner) = ast {
        ast = inner;
    }
    if !matches!(ast, Expr::Value(value) if matches!(value.value, AstValue::Placeholder(_))) {
        return;
    }
    if let ExprKind::Cast { expr, .. } = bound.node()
        && matches!(expr.node(), ExprKind::Literal(_))
    {
        let value = expr.to_expr();
        *bound = value;
    } else if let Some(data_type) = bound.bind_slot_type_mut() {
        *data_type = DataType::Varchar { max_len: None };
    }
}

fn bind_like_escape_char(
    escape_char: Option<&sqlparser::ast::ValueWithSpan>,
) -> Result<Option<char>, DbError> {
    let Some(escape_char) = escape_char else {
        return Ok(None);
    };
    let text = match &escape_char.value {
        AstValue::SingleQuotedString(text)
        | AstValue::DoubleQuotedString(text)
        | AstValue::EscapedStringLiteral(text)
        | AstValue::UnicodeStringLiteral(text)
        | AstValue::NationalStringLiteral(text) => text.as_str(),
        AstValue::QuoteDelimitedStringLiteral(text)
        | AstValue::NationalQuoteDelimitedStringLiteral(text) => text.value.as_str(),
        other => {
            return Err(DbError::TypeMismatch(format!(
                "LIKE ESCAPE must be a one-character string, got `{other}`"
            )));
        }
    };
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Ok(Some(ch)),
        _ => Err(DbError::TypeMismatch(
            "LIKE ESCAPE must be exactly one character".into(),
        )),
    }
}

fn bind_extract_field(field: &DateTimeField) -> Result<ExtractField, DbError> {
    match field {
        DateTimeField::Year | DateTimeField::Years => Ok(ExtractField::Year),
        DateTimeField::Month | DateTimeField::Months => Ok(ExtractField::Month),
        DateTimeField::Day | DateTimeField::Days => Ok(ExtractField::Day),
        DateTimeField::Hour | DateTimeField::Hours => Ok(ExtractField::Hour),
        DateTimeField::Minute | DateTimeField::Minutes => Ok(ExtractField::Minute),
        DateTimeField::Second | DateTimeField::Seconds => Ok(ExtractField::Second),
        DateTimeField::Quarter => Ok(ExtractField::Quarter),
        DateTimeField::DayOfWeek | DateTimeField::Dow => Ok(ExtractField::DayOfWeek),
        DateTimeField::DayOfYear | DateTimeField::Doy => Ok(ExtractField::DayOfYear),
        DateTimeField::Microsecond | DateTimeField::Microseconds => Ok(ExtractField::Microsecond),
        DateTimeField::Epoch => Ok(ExtractField::Epoch),
        other => Err(DbError::Unsupported(format!(
            "unsupported EXTRACT field `{other}`"
        ))),
    }
}

/// The first column type of a subquery and the blocks out it reads.
pub type SubqueryDescriber<'a> =
    dyn Fn(&ScalarSubqueryCapture) -> Result<(DataType, usize), DbError> + 'a;

/// How the rows of a captured subquery are consumed.
enum Subquery {
    Scalar,
    Exists,
    List,
}

/// `EXISTS (SELECT 1 FROM (query) alias (columns) WHERE condition)`.
fn row_exists(
    query: &sqlparser::ast::Query,
    columns: Vec<sqlparser::ast::Ident>,
    condition: Expr,
) -> Expr {
    use sqlparser::ast;
    let select = ast::Select {
        select_token: ast::helpers::attached_token::AttachedToken::empty(),
        optimizer_hints: Vec::new(),
        distinct: None,
        select_modifiers: None,
        top: None,
        top_before_distinct: false,
        projection: vec![ast::SelectItem::UnnamedExpr(Expr::Value(
            ast::Value::Number("1".into(), false).with_empty_span(),
        ))],
        exclude: None,
        into: None,
        from: vec![ast::TableWithJoins {
            relation: ast::TableFactor::Derived {
                lateral: false,
                subquery: Box::new(query.clone()),
                alias: Some(ast::TableAlias {
                    explicit: false,
                    name: ast::Ident::with_quote('"', "__ROWS"),
                    columns: columns
                        .into_iter()
                        .map(|name| ast::TableAliasColumnDef {
                            name,
                            data_type: None,
                        })
                        .collect(),
                    at: None,
                }),
                sample: None,
            },
            joins: Vec::new(),
        }],
        lateral_views: Vec::new(),
        prewhere: None,
        selection: Some(condition),
        connect_by: Vec::new(),
        group_by: ast::GroupByExpr::Expressions(Vec::new(), Vec::new()),
        cluster_by: Vec::new(),
        distribute_by: Vec::new(),
        sort_by: Vec::new(),
        having: None,
        named_window: Vec::new(),
        qualify: None,
        window_before_qualify: false,
        value_table_mode: None,
        flavor: ast::SelectFlavor::Standard,
    };
    Expr::Exists {
        subquery: Box::new(ast::Query {
            with: None,
            body: Box::new(ast::SetExpr::Select(Box::new(select))),
            order_by: None,
            limit_clause: None,
            fetch: None,
            locks: Vec::new(),
            for_clause: None,
            settings: None,
            format_clause: None,
            pipe_operators: Vec::new(),
        }),
        negated: false,
    }
}

fn window_fault(fault: trixdb_core::NamedWindowFault, name: &str) -> DbError {
    DbError::Rule(trixdb_core::Rule::NamedWindow(fault, name.to_string()))
}

#[derive(Clone)]
pub struct Binder<'a> {
    binds: &'a [Value],
    config: &'a dyn BindConfig,
    /// The frontend of this compilation, chosen once when it starts.
    frontend: &'a dyn FrontendOps,
    /// Lexical slot assignment fixed at parse time. The binder never
    /// allocates positions: every placeholder already carries an internal
    /// occurrence id, and this map is the only way to resolve it.
    layout: &'a crate::frontend::bind::BindLayout,
    /// Scalar subqueries captured during binding, in slot order. The planner
    /// drains this table after binding projection expressions.
    pub scalar_subqueries: Vec<ScalarSubqueryCapture>,
    /// Whether each capture in [`Self::scalar_subqueries`] reads the outer
    /// query block, in the same slot order.
    pub scalar_subquery_correlated: Vec<bool>,
    /// Analytic calls captured while binding a select list, with the row
    /// position of the first appended window column. `None` rejects them.
    pub windows: Option<(usize, Vec<WindowSpec>)>,
    /// The `WINDOW` clause of the query block, each definition complete.
    pub named_windows: Vec<(String, sqlparser::ast::WindowSpec)>,
    /// Position gate: scalar subquery evaluation machinery exists only in
    /// the projection pipeline, so the planner enables capture strictly
    /// while binding projection expressions. Everywhere else the honest
    /// unsupported error fires at bind time.
    pub allow_scalar_subqueries: bool,
    /// Binds the body of a captured subquery for the type of its first column
    /// and how many blocks out it reads, so an expression over the subquery
    /// has its real type from the start.
    pub describe_subquery: Option<&'a SubqueryDescriber<'a>>,
    /// CONNECT BY PRIOR scope and concatenation shift. Set by the planner
    /// strictly while binding the connect condition: ordinary references
    /// resolve against the candidate-child scope, while a PRIOR subtree
    /// binds here and every column index in it shifts past the child half
    /// of the concatenated evaluation row.
    pub prior_scope: Option<(Scope, usize)>,
    /// `ORDER SIBLINGS BY` keys, taken by the CONNECT BY of the query block.
    pub sibling_order: Option<Vec<sqlparser::ast::OrderByExpr>>,
    /// Outer scope chain for binding a subquery body: when a column
    /// reference misses the inner scope, resolution cascades here and the
    /// hit substitutes a literal — the row value when evaluating, NULL when
    /// probe-planning. `outer_reach` counts the enclosing blocks read, 0 for
    /// which decides caching.
    pub outer_scope: Option<Scope>,
    pub outer_values: Option<std::sync::Arc<Vec<Value>>>,
    pub outer_reach: usize,
    /// Sequence pseudocolumn references (`seq.NEXTVAL`/`seq.CURRVAL`) are
    /// legal only in a final projection or DML value position (Q2.2). Every
    /// other binding context — predicates, grouping, ordering, joins —
    /// leaves this false so references are rejected at bind time.
    pub allow_sequence_refs: bool,
    /// One stable UTC instant in microseconds for the whole statement
    /// (D3.3). NOW()/SYSDATE/SYSTIMESTAMP substitute this exact value at
    /// bind time so every row and every occurrence in the statement agree.
    /// Captured once when the binder is constructed; clones share it. The
    /// one-shot plan architecture makes binder construction part of the
    /// statement boundary — prepared-plan caching (P2) must re-capture per
    /// execution and is documented in the roadmap ledger.
    statement_instant: i64,
    /// When true, placeholders compile to `BoundExpr::BindSlot` instead of
    /// reading `self.binds`, allowing bind-independent `LogicalQuery` templates.
    pub defer_binds: bool,
    /// When true, `USER` / `UID` / `LAST_INSERT_ID` / session zone compile to
    /// runtime slots resolved once from the statement frame, not literals.
    pub capture_bind_slots: bool,
    /// With `capture_bind_slots`, also keeps MySQL `CURDATE()` and `USER()`
    /// free of bind-time values, and leaves variable reads to the caller's
    /// cache key, so a column default stays reusable.
    pub slot_definition_values: bool,
    /// The GROUP BY expressions current while binding a grouped select list or
    /// HAVING clause; `GROUPING(expr)` matches its arguments here.
    pub grouping_group_exprs: Option<Vec<BoundExpr>>,
    /// Whether the current query block has a super-aggregate grouping
    /// modifier (`WITH ROLLUP`).
    pub grouping_is_rollup: bool,
    /// Set if binding observed constructs whose structure depends on the
    /// execution moment or bind value types (statement clock, temporal `+/-` bind).
    pub template_uncacheable: bool,
}

impl<'a> Binder<'a> {
    pub fn new(
        binds: &'a [Value],
        config: &'a dyn BindConfig,
        frontend: &'a dyn FrontendOps,
        layout: &'a crate::frontend::bind::BindLayout,
    ) -> Self {
        Self {
            allow_sequence_refs: false,
            binds,
            config,
            frontend,
            layout,
            scalar_subqueries: Vec::new(),
            scalar_subquery_correlated: Vec::new(),
            windows: None,
            named_windows: Vec::new(),
            allow_scalar_subqueries: false,
            describe_subquery: None,
            prior_scope: None,
            sibling_order: None,
            outer_scope: None,
            outer_values: None,
            outer_reach: 0,
            statement_instant: now_micros(),
            defer_binds: false,
            capture_bind_slots: false,
            slot_definition_values: false,
            grouping_group_exprs: None,
            grouping_is_rollup: false,
            template_uncacheable: false,
        }
    }

    pub fn layout(&self) -> &crate::frontend::bind::BindLayout {
        self.layout
    }

    pub fn dialect(&self) -> Dialect {
        self.config.dialect()
    }

    /// The statement clock reading substituted for NOW()/SYSDATE/
    /// SYSTIMESTAMP: one stable UTC instant shared by every occurrence and
    /// every row of the executing statement (D3.3).
    fn statement_timestamp(&mut self) -> BoundExpr {
        if self.capture_bind_slots {
            return BoundExpr::runtime_slot(
                trixdb_ir::RuntimeSlot::ClockMicros,
                DataType::timestamp(),
            );
        }
        self.template_uncacheable = true;
        BoundExpr::literal(Value::Timestamp(self.statement_instant))
    }

    /// The statement clock cut to `precision` fraction digits.
    fn truncated_timestamp(&mut self, precision: u8) -> BoundExpr {
        let data_type = DataType::Timestamp { precision };
        if self.capture_bind_slots {
            return BoundExpr::runtime_slot(
                trixdb_ir::RuntimeSlot::ClockTruncated(precision),
                data_type,
            );
        }
        self.template_uncacheable = true;
        BoundExpr::cast(
            BoundExpr::literal(Value::Timestamp(
                trixdb_core::datetime::truncate_to_precision(self.statement_instant, precision),
            )),
            data_type,
        )
    }

    /// Oracle describes `DATE` literals, `SYSDATE` and `CURRENT_DATE` as
    /// `DATE`, not `TIMESTAMP`; the value representation is shared.
    fn oracle_date(&self, expr: BoundExpr, is_date: bool) -> BoundExpr {
        if is_date && self.config.semantics().date_values_are_date {
            BoundExpr::cast(expr, DataType::Date)
        } else {
            expr
        }
    }

    /// The statement clock with a zone: the session zone's offset at that
    /// instant (`CURRENT_TIMESTAMP`), or UTC (`SYSTIMESTAMP`).
    fn zoned_timestamp(&mut self, session_zone: bool) -> BoundExpr {
        if self.capture_bind_slots {
            return BoundExpr::runtime_slot(
                if session_zone {
                    trixdb_ir::RuntimeSlot::ClockSessionZoned
                } else {
                    trixdb_ir::RuntimeSlot::ClockUtcZoned
                },
                DataType::TimestampTz {
                    precision: trixdb_core::DEFAULT_TIMESTAMP_PRECISION,
                },
            );
        }
        self.template_uncacheable = true;
        BoundExpr::literal(Value::TimestampTz {
            utc_micros: self.statement_instant,
            offset_minutes: if session_zone {
                self.config.offset_at(self.statement_instant)
            } else {
                0
            },
        })
    }

    /// Record a subquery and return the marker its value is read through.
    fn capture_subquery(
        &mut self,
        query: Box<sqlparser::ast::Query>,
        scope: &Scope,
        kind: Subquery,
    ) -> Result<BoundExpr, DbError> {
        let capture = ScalarSubqueryCapture {
            query,
            outer_scope: scope.clone().enclosed_by(self.outer_scope.as_ref()),
            first_row_only: matches!(kind, Subquery::Exists),
            list: matches!(kind, Subquery::List),
        };
        let mut data_type = match kind {
            Subquery::Exists => DataType::Int64,
            _ => DataType::Varchar { max_len: None },
        };
        let mut correlated = false;
        if let Some(describe) = self.describe_subquery {
            let (first, reach) = describe(&capture)?;
            correlated = reach > 0;
            if !capture.first_row_only {
                data_type = first;
            }
            self.reaches(reach.saturating_sub(1));
        }
        self.scalar_subqueries.push(capture);
        self.scalar_subquery_correlated.push(correlated);
        Ok(BoundExpr::scalar_subquery(
            self.scalar_subqueries.len() - 1,
            data_type,
        ))
    }

    /// `left op ANY|ALL (...)`, over a subquery or a list of values.
    fn bind_any_all(
        &mut self,
        left: &Expr,
        op: &BinaryOperator,
        right: &Expr,
        all: bool,
        scope: &Scope,
    ) -> Result<BoundExpr, DbError> {
        let Some(compare) = ir_binary_op(op)?.comparison() else {
            return Err(DbError::Syntax(format!(
                "`{op}` cannot be quantified with ANY or ALL"
            )));
        };
        let query = match right {
            Expr::Subquery(query) => query,
            Expr::Nested(inner) if matches!(inner.as_ref(), Expr::Subquery(_)) => {
                return self.bind_any_all(left, op, inner, all, scope);
            }
            values => {
                let values = match values {
                    Expr::Tuple(values) => values.as_slice(),
                    Expr::Nested(value) => std::slice::from_ref(&**value),
                    value => std::slice::from_ref(value),
                };
                let join = if all {
                    BinaryOperator::And
                } else {
                    BinaryOperator::Or
                };
                let tests = values
                    .iter()
                    .map(|value| Expr::BinaryOp {
                        left: Box::new(left.clone()),
                        op: op.clone(),
                        right: Box::new(value.clone()),
                    })
                    .reduce(|left, right| Expr::BinaryOp {
                        left: Box::new(left),
                        op: join.clone(),
                        right: Box::new(right),
                    })
                    .ok_or_else(|| DbError::Syntax("empty ANY or ALL list".into()))?;
                return self.bind(&tests, scope);
            }
        };
        if !self.allow_scalar_subqueries {
            return Err(DbError::Unsupported(
                "subqueries are not supported in this position".into(),
            ));
        }
        // `<> ALL` is `NOT IN`, which has the better plans.
        if all && compare == trixdb_ir::CompareOp::NotEq {
            return self.bind_quantified(left, trixdb_ir::Quantified::IN, query, true, scope);
        }
        let test = trixdb_ir::Quantified { op: compare, all };
        self.bind_quantified(left, test, query, false, scope)
    }

    fn bind_quantified(
        &mut self,
        left: &Expr,
        test: trixdb_ir::Quantified,
        query: &sqlparser::ast::Query,
        negated: bool,
        scope: &Scope,
    ) -> Result<BoundExpr, DbError> {
        let Expr::Tuple(operands) = left else {
            let needle = self.bind(left, scope)?;
            let list = self.capture_subquery(Box::new(query.clone()), scope, Subquery::List)?;
            return Ok(BoundExpr::in_subquery(needle, list, test, negated));
        };
        if test != trixdb_ir::Quantified::IN {
            return Err(DbError::Unsupported(
                "a row can only be compared with ANY or ALL rows for equality".into(),
            ));
        }
        // A row equals another when every pair is equal, and whether it does
        // is unknown when no pair differs but one compares with NULL. Both
        // questions are put to the subquery's rows.
        let column =
            |index: usize| sqlparser::ast::Ident::with_quote('"', format!("__ROW_{index}"));
        let equal = operands
            .iter()
            .enumerate()
            .map(|(index, operand)| Expr::BinaryOp {
                left: Box::new(Expr::Identifier(column(index))),
                op: BinaryOperator::Eq,
                right: Box::new(operand.clone()),
            })
            .reduce(|left, right| Expr::BinaryOp {
                left: Box::new(left),
                op: BinaryOperator::And,
                right: Box::new(right),
            })
            .ok_or_else(|| DbError::Syntax("empty row value".into()))?;
        let rows = |condition: Expr| {
            row_exists(query, (0..operands.len()).map(column).collect(), condition)
        };
        let found = self.bind(&rows(equal.clone()), scope)?;
        let unknown = self.bind(
            &rows(Expr::IsNull(Box::new(Expr::Nested(Box::new(equal))))),
            scope,
        )?;
        let truth = |value: bool| BoundExpr::literal(Value::Bool(value));
        Ok(BoundExpr::case(
            None,
            vec![
                (found, truth(!negated)),
                (unknown, BoundExpr::literal(Value::Null)),
            ],
            Some(Box::new(truth(negated))),
        ))
    }

    pub fn bind(&mut self, expr: &Expr, scope: &Scope) -> Result<BoundExpr, DbError> {
        let bound = self.bind_node(expr, scope)?;
        let frontend = self.frontend;
        frontend.complete(self, bound)
    }

    fn bind_node(&mut self, expr: &Expr, scope: &Scope) -> Result<BoundExpr, DbError> {
        // Vendor forms belong to the frontend; what it leaves is shared.
        let frontend = self.frontend;
        if let Some(bound) = frontend.lower_expression(self, expr, scope)? {
            return Ok(bound);
        }
        match expr {
            Expr::Identifier(ident) => self.bind_identifier(ident, scope),
            Expr::CompoundIdentifier(parts) => self.bind_compound_identifier(parts, scope),
            Expr::Nested(inner) => self.bind(inner, scope),
            Expr::Subquery(query) => {
                if !self.allow_scalar_subqueries {
                    return Err(DbError::Unsupported(
                        "scalar subqueries are only supported in projection positions".into(),
                    ));
                }
                self.capture_subquery(query.clone(), scope, Subquery::Scalar)
            }
            Expr::InSubquery {
                expr,
                subquery,
                negated,
            } => {
                if !self.allow_scalar_subqueries {
                    return Err(DbError::Unsupported(
                        "IN subqueries are only supported in projection and WHERE positions".into(),
                    ));
                }
                self.bind_quantified(expr, trixdb_ir::Quantified::IN, subquery, *negated, scope)
            }
            Expr::Exists { subquery, negated } => {
                if !self.allow_scalar_subqueries {
                    return Err(DbError::Unsupported(
                        "EXISTS subqueries are only supported in projection and WHERE positions"
                            .into(),
                    ));
                }
                // EXISTS semantics reduce to row presence. Evaluation is
                // presence-based (see first_row_only in SubqueryEvalExec), so
                // the projection values themselves are irrelevant — except
                // that projection shape can change CARDINALITY: an ungrouped
                // aggregate query produces exactly one row even over empty
                // input, DISTINCT/GROUP BY collapse rows and HAVING filters
                // them. Flat row-multiplying queries keep their input
                // cardinality under any projection, so rewriting those to a
                // constant is semantics-preserving and skips evaluating
                // projection expressions that row presence never consumes.
                // Anything cardinality-affecting keeps its original
                // projection unmodified.
                let mut query = (**subquery).clone();
                if let sqlparser::ast::SetExpr::Select(select) = query.body.as_mut()
                    && select.distinct.is_none()
                    && select.having.is_none()
                    && matches!(
                        &select.group_by,
                        sqlparser::ast::GroupByExpr::Expressions(exprs, _) if exprs.is_empty()
                    )
                    && select.projection.iter().all(|item| match item {
                        sqlparser::ast::SelectItem::UnnamedExpr(expr)
                        | sqlparser::ast::SelectItem::ExprWithAlias { expr, .. } => {
                            !ast_contains_function_call(expr)
                        }
                        _ => false,
                    })
                {
                    select.projection = vec![sqlparser::ast::SelectItem::UnnamedExpr(Expr::Value(
                        sqlparser::ast::ValueWithSpan {
                            value: sqlparser::ast::Value::Number("1".into(), false),
                            span: sqlparser::tokenizer::Span::empty(),
                        },
                    ))];
                }
                // EXISTS == the rewritten scalar IS NOT NULL; NOT EXISTS
                // inverts. Both ride the ordinary IsNull machinery.
                let found = self.capture_subquery(Box::new(query), scope, Subquery::Exists)?;
                Ok(BoundExpr::is_null(found, !*negated))
            }
            Expr::AnyOp {
                left,
                compare_op,
                right,
                ..
            } => self.bind_any_all(left, compare_op, right, false, scope),
            Expr::AllOp {
                left,
                compare_op,
                right,
            } => self.bind_any_all(left, compare_op, right, true, scope),
            Expr::Value(value) => self.bind_literal(value),
            Expr::TypedString(typed) => {
                let raw = typed
                    .value
                    .value
                    .clone()
                    .into_string()
                    .ok_or_else(|| DbError::Syntax("typed literal must be a string".into()))?;
                match typed.data_type {
                    AstDataType::Date | AstDataType::TimestampNtz(_) => {
                        let literal = BoundExpr::literal(Value::Timestamp(parse_timestamp(&raw)?));
                        Ok(self.oracle_date(literal, matches!(typed.data_type, AstDataType::Date)))
                    }
                    // A literal carrying an offset is zone-aware.
                    AstDataType::Timestamp(_, _) => {
                        let (utc_micros, offset_minutes) = parse_timestamp_tz(&raw)?;
                        let zoned = utc_micros != local_micros(utc_micros, offset_minutes)
                            || parse_timestamp(raw.trim()).is_err();
                        Ok(BoundExpr::literal(if zoned {
                            Value::TimestampTz {
                                utc_micros,
                                offset_minutes,
                            }
                        } else {
                            Value::Timestamp(utc_micros)
                        }))
                    }
                    _ => {
                        let target = self.frontend.data_type(&typed.data_type)?;
                        let coerced = coerce_value(self.normalize_string(raw), &target)?;
                        Ok(BoundExpr::literal(coerced))
                    }
                }
            }
            Expr::Interval(interval) => interval_literal(interval).map(BoundExpr::literal),
            Expr::UnaryOp { op, expr } => {
                Ok(BoundExpr::unary(ir_unary_op(op)?, self.bind(expr, scope)?))
            }
            Expr::IsUnknown(inner) => Ok(BoundExpr::is_null(self.bind(inner, scope)?, false)),
            Expr::IsNotUnknown(inner) => Ok(BoundExpr::is_null(self.bind(inner, scope)?, true)),
            Expr::BinaryOp { left, op, right } => {
                let bound_left = self.bind(left, scope)?;
                let bound_right = self.bind(right, scope)?;
                let (mut bound_left, mut bound_right) = match frontend.temporal_arithmetic(
                    (left, right),
                    op,
                    bound_left,
                    bound_right,
                ) {
                    Ok(lowered) => return Ok(lowered),
                    Err(operands) => operands,
                };
                let open = |side: &BoundExpr| {
                    matches!(
                        side.node(),
                        ExprKind::BindSlot { .. } | ExprKind::Outer { .. }
                    )
                };
                // An outer column has its declared type; a parameter's type is
                // only its value's.
                let parameter = |side: &BoundExpr| matches!(side.node(), ExprKind::BindSlot { .. });
                if self.defer_binds
                    && (open(&bound_left) || open(&bound_right))
                    && matches!(op, BinaryOperator::Plus | BinaryOperator::Minus)
                    && (bound_left.data_type().is_temporal()
                        || bound_right.data_type().is_temporal()
                        // Two parameters may both be dates, which only their
                        // values tell.
                        || (parameter(&bound_left) && parameter(&bound_right)))
                {
                    self.template_uncacheable = true;
                }
                if matches!(
                    op,
                    BinaryOperator::Eq
                        | BinaryOperator::NotEq
                        | BinaryOperator::Lt
                        | BinaryOperator::LtEq
                        | BinaryOperator::Gt
                        | BinaryOperator::GtEq
                ) {
                    untype_compared_bind(left, &mut bound_left);
                    untype_compared_bind(right, &mut bound_right);
                    normalize_literal(&bound_left, &mut bound_right);
                    normalize_literal(&bound_right, &mut bound_left);
                }
                Ok(BoundExpr::binary(
                    bound_left,
                    ir_binary_op(op)?,
                    bound_right,
                ))
            }
            Expr::IsNull(inner) => Ok(BoundExpr::is_null(self.bind(inner, scope)?, false)),
            Expr::IsNotNull(inner) => Ok(BoundExpr::is_null(self.bind(inner, scope)?, true)),
            Expr::IsTrue(inner) => Ok(BoundExpr::is_bool(self.bind(inner, scope)?, true, false)),
            Expr::IsNotTrue(inner) => Ok(BoundExpr::is_bool(self.bind(inner, scope)?, true, true)),
            Expr::IsFalse(inner) => Ok(BoundExpr::is_bool(self.bind(inner, scope)?, false, false)),
            Expr::IsNotFalse(inner) => {
                Ok(BoundExpr::is_bool(self.bind(inner, scope)?, false, true))
            }
            Expr::Between {
                expr: inner,
                negated,
                low,
                high,
            } => {
                let probe = self.bind(inner, scope)?;
                let mut lower = self.bind(low, scope)?;
                let mut upper = self.bind(high, scope)?;
                untype_compared_bind(low, &mut lower);
                untype_compared_bind(high, &mut upper);
                Ok(BoundExpr::between(probe, *negated, lower, upper))
            }
            Expr::InList {
                expr: inner,
                list,
                negated,
            } => {
                let probe = self.bind(inner, scope)?;
                let mut items = list
                    .iter()
                    .map(|item| self.bind(item, scope))
                    .collect::<Result<Vec<_>, _>>()?;
                for (ast, item) in list.iter().zip(&mut items) {
                    untype_compared_bind(ast, item);
                    normalize_literal(&probe, item);
                }
                Ok(BoundExpr::in_list(probe, items, *negated))
            }
            Expr::Like {
                negated,
                expr: inner,
                pattern,
                escape_char,
                ..
            } => Ok(BoundExpr::like(
                self.bind(inner, scope)?,
                *negated,
                self.bind(pattern, scope)?,
                false,
                bind_like_escape_char(escape_char.as_ref())?,
            )),
            Expr::ILike {
                negated,
                expr: inner,
                pattern,
                escape_char,
                ..
            } => Ok(BoundExpr::like(
                self.bind(inner, scope)?,
                *negated,
                self.bind(pattern, scope)?,
                true,
                bind_like_escape_char(escape_char.as_ref())?,
            )),
            Expr::Function(function) => self.bind_function(function, scope),
            Expr::Cast {
                kind,
                expr: inner,
                data_type,
                ..
            } => {
                if matches!(kind, CastKind::TryCast | CastKind::SafeCast) {
                    return Err(DbError::Unsupported("TRY_CAST is not supported".into()));
                }
                Ok(BoundExpr::cast(
                    self.bind(inner, scope)?,
                    self.frontend.data_type(data_type)?,
                ))
            }
            Expr::Case {
                operand,
                conditions,
                else_result,
                ..
            } => {
                let operand = operand
                    .as_ref()
                    .map(|expr| self.bind(expr, scope).map(Box::new))
                    .transpose()?;
                let mut bound_conditions = Vec::with_capacity(conditions.len());
                for CaseWhen { condition, result } in conditions {
                    bound_conditions
                        .push((self.bind(condition, scope)?, self.bind(result, scope)?));
                }
                Ok(BoundExpr::case(
                    operand,
                    bound_conditions,
                    else_result
                        .as_ref()
                        .map(|expr| self.bind(expr, scope).map(Box::new))
                        .transpose()?,
                ))
            }
            Expr::Substring {
                expr: inner,
                substring_from,
                substring_for,
                ..
            } => {
                // sqlparser renders SUBSTR(x, p[, n]) — including the driver
                // metadata idiom — as a dedicated node rather than a
                // function call. Semantics are the shared 1-based primitive.
                let mut args = vec![self.bind(inner, scope)?];
                match substring_from {
                    Some(from) => args.push(self.bind(from, scope)?),
                    None => {
                        return Err(DbError::Unsupported(
                            "SUBSTRING without a position is not supported".into(),
                        ));
                    }
                }
                if let Some(for_len) = substring_for {
                    args.push(self.bind(for_len, scope)?);
                }
                Ok(BoundExpr::scalar(ScalarFunc::Substr, args))
            }
            Expr::Trim {
                trim_where,
                trim_what,
                expr: inner,
                trim_characters,
            } => {
                let side = match trim_where {
                    Some(TrimWhereField::Leading) => TrimSide::Leading,
                    Some(TrimWhereField::Trailing) => TrimSide::Trailing,
                    Some(TrimWhereField::Both) | None => TrimSide::Both,
                };
                let mut args = vec![self.bind(inner, scope)?];
                if let Some(what) = trim_what {
                    args.push(self.bind(what, scope)?);
                } else if let Some(chars) = trim_characters
                    && !chars.is_empty()
                {
                    if chars.len() == 1 {
                        args.push(self.bind(&chars[0], scope)?);
                    } else {
                        return Err(DbError::Unsupported(
                            "TRIM with multiple character arguments is not supported".into(),
                        ));
                    }
                }
                Ok(BoundExpr::scalar(ScalarFunc::Trim(side), args))
            }
            Expr::Position { expr: needle, r#in } => Ok(BoundExpr::scalar(
                ScalarFunc::Instr,
                vec![self.bind(r#in, scope)?, self.bind(needle, scope)?],
            )),
            Expr::Extract { field, expr, .. } => {
                let extract_field = bind_extract_field(field)?;
                Ok(BoundExpr::scalar(
                    ScalarFunc::Extract(extract_field),
                    vec![self.bind(expr, scope)?],
                ))
            }
            Expr::Ceil { expr, field } => {
                if !matches!(
                    field,
                    CeilFloorKind::DateTimeField(DateTimeField::NoDateTime)
                ) {
                    return Err(DbError::Unsupported(
                        "CEIL with datetime field or scale is not supported".into(),
                    ));
                }
                Ok(BoundExpr::scalar(
                    ScalarFunc::Ceil,
                    vec![self.bind(expr, scope)?],
                ))
            }
            Expr::Floor { expr, field } => {
                if !matches!(
                    field,
                    CeilFloorKind::DateTimeField(DateTimeField::NoDateTime)
                ) {
                    return Err(DbError::Unsupported(
                        "FLOOR with datetime field or scale is not supported".into(),
                    ));
                }
                Ok(BoundExpr::scalar(
                    ScalarFunc::Floor,
                    vec![self.bind(expr, scope)?],
                ))
            }
            other => Err(DbError::Unsupported(format!(
                "unsupported expression `{other}`"
            ))),
        }
    }

    /// A column of an input row as the session reads it: a `WITH LOCAL TIME
    /// ZONE` instant is shown in the session zone.
    pub fn column_read(&self, index: usize, column: &ScopeColumn) -> BoundExpr {
        let column = BoundExpr::column(index, column.data_type.clone(), column.declared.clone());
        let minutes = self.config.time_zone_minutes();
        match column.data_type() {
            DataType::TimestampLtz { .. } if minutes != 0 => {
                BoundExpr::scalar(ScalarFunc::LocalTimestamp(minutes), vec![column])
            }
            _ => column,
        }
    }

    fn last_insert_id(&self) -> BoundExpr {
        if self.capture_bind_slots {
            BoundExpr::runtime_slot(trixdb_ir::RuntimeSlot::LastInsertId, DataType::Int64)
        } else {
            BoundExpr::literal(Value::Int64(
                i64::try_from(self.config.last_insert_id()).unwrap_or(i64::MAX),
            ))
        }
    }

    fn previous_row_count(&self) -> BoundExpr {
        if self.capture_bind_slots {
            BoundExpr::runtime_slot(trixdb_ir::RuntimeSlot::PreviousRowCount, DataType::Int64)
        } else {
            BoundExpr::literal(Value::Int64(self.config.row_count()))
        }
    }

    fn bind_identifier(&mut self, ident: &Ident, scope: &Scope) -> Result<BoundExpr, DbError> {
        let name = self.frontend.normalize_ident(ident);
        if ident.quote_style.is_none() {
            let frontend = self.frontend;
            if let Some(bound) = frontend.lower_identifier(self, &name, scope)? {
                return Ok(bound);
            }
        }
        let index = match scope.resolve(None, &name) {
            Ok(index) => index,
            // An unqualified name the subquery's own tables lack falls to the
            // enclosing query, as in Oracle.
            Err(DbError::ColumnNotFound(missing)) => {
                return match self.resolve_outer(None, &name)? {
                    Some(bound) => Ok(bound),
                    None => Err(DbError::ColumnNotFound(missing)),
                };
            }
            Err(other) => return Err(other),
        };
        Ok(self.column_read(index, &scope.columns[index]))
    }

    /// Note that this block reads a column `blocks` query blocks out.
    pub fn reaches(&mut self, blocks: usize) {
        self.outer_reach = self.outer_reach.max(blocks);
    }

    /// Correlate a reference against the outer scope chain when binding a
    /// subquery body. The hit substitutes the row value as a literal — the
    /// engine's literal-baking architecture makes per-row re-planning the
    /// evaluation mechanism, so correlation is exactly value substitution.
    /// Probe planning passes no values and substitutes NULL purely for
    /// shape validation; `outer_reach` records the correlation.
    fn resolve_outer(
        &mut self,
        qualifier: Option<&str>,
        name: &str,
    ) -> Result<Option<BoundExpr>, DbError> {
        let Some(outer) = self.outer_scope.clone() else {
            return Ok(None);
        };

        let Ok(index) = outer.resolve(qualifier, name) else {
            return Ok(None);
        };
        self.reaches(usize::from(outer.columns[index].depth) + 1);
        // A program template records the correlation; its values arrive when
        // the program is opened for an outer row.
        if self.capture_bind_slots && self.outer_values.is_none() {
            return Ok(Some(BoundExpr::outer(
                index,
                outer.columns[index].data_type.clone(),
                outer.columns[index].nullable,
            )));
        }
        let value = self
            .outer_values
            .as_ref()
            .and_then(|values| values.get(index).cloned())
            .unwrap_or(Value::Null);
        Ok(Some(BoundExpr::literal(value)))
    }

    /// Bind `seq.NEXTVAL`/`seq.CURRVAL` against the catalog. The reference
    /// captures the sequence identity (id + schema + name) at bind time;
    /// allocation happens per qualifying row at the final projection or DML
    /// point, never during binding (Q2.2).
    fn bind_sequence_reference(&mut self, normalized: &[String]) -> Result<BoundExpr, DbError> {
        if !self.allow_sequence_refs {
            return Err(DbError::Unsupported(
                "sequence references are only supported in a final projection or DML value position"
                    .into(),
            ));
        }
        if !self.config.semantics().sequences {
            return Err(DbError::Unsupported(
                "sequence pseudocolumns are Oracle-only syntax".into(),
            ));
        }
        let terminal = normalized.last().expect("terminal checked").as_str();
        let sequence_parts = &normalized[..normalized.len() - 1];
        let (schema, name) = match sequence_parts {
            [name] => (self.config.schema().to_string(), name.clone()),
            [schema, name] => (schema.clone(), name.clone()),
            _ => {
                return Err(DbError::Unsupported(
                    "sequence references support at most schema.sequence".into(),
                ));
            }
        };
        // The catalog lookup requires planner context the binder does not
        // carry; resolution happens in a dedicated pass over the bound tree
        // (resolve_sequence_refs) before execution.
        Ok(BoundExpr::sequence_ref(
            None,
            schema,
            name,
            if terminal == "NEXTVAL" {
                SequenceOp::Next
            } else {
                SequenceOp::Current
            },
        ))
    }

    fn bind_compound_identifier(
        &mut self,
        parts: &[Ident],
        scope: &Scope,
    ) -> Result<BoundExpr, DbError> {
        if parts.len() == 1 {
            return self.bind_identifier(&parts[0], scope);
        }
        let normalized = parts
            .iter()
            .map(|part| self.frontend.normalize_ident(part))
            .collect::<Vec<_>>();
        if normalized
            .last()
            .is_some_and(|part| part == "NEXTVAL" || part == "CURRVAL")
        {
            return self.bind_sequence_reference(&normalized);
        }
        let (qualifier, column) = match normalized.as_slice() {
            [qualifier, column] => (qualifier.clone(), column.clone()),
            [schema, table, column] => (format!("{schema}.{table}"), column.clone()),
            _ => {
                return Err(DbError::Unsupported(
                    "too many qualification parts in column reference".into(),
                ));
            }
        };
        // Prefer exact alias qualification, but accept schema.table qualification.
        let resolved = scope.resolve(Some(&qualifier), &column).or_else(|_| {
            let alias = qualifier
                .rsplit('.')
                .next()
                .unwrap_or(&qualifier)
                .to_string();
            scope.resolve(Some(&alias), &column)
        });
        match resolved {
            Ok(index) => Ok(self.column_read(index, &scope.columns[index])),
            Err(err) => {
                let alias = qualifier
                    .rsplit('.')
                    .next()
                    .unwrap_or(&qualifier)
                    .to_string();
                if let Some(bound) = self.resolve_outer(Some(&alias), &column)? {
                    return Ok(bound);
                }
                Err(err)
            }
        }
    }

    fn bind_literal(
        &mut self,
        value: &sqlparser::ast::ValueWithSpan,
    ) -> Result<BoundExpr, DbError> {
        let value = match &value.value {
            AstValue::Number(text, _) => {
                if !text.contains(['.', 'e', 'E'])
                    && let Ok(v) = text.parse::<i64>()
                {
                    Value::Int64(v)
                } else if self.config.semantics().rounds_long_literals {
                    Value::Decimal(trixdb_core::numeric::parse_rounded_decimal(text)?)
                } else {
                    // Exact conversion only: plain parsing rounds input with
                    // too many significant digits, which can silently make
                    // unequal literals compare equal, including in keys and
                    // index bounds (finding D). Scientific notation is
                    // normalized by exact decimal-point movement, never by
                    // arithmetic that could round.
                    Value::Decimal(trixdb_core::numeric::parse_exact_decimal(text)?)
                }
            }
            AstValue::SingleQuotedString(s)
            | AstValue::DoubleQuotedString(s)
            | AstValue::EscapedStringLiteral(s)
            | AstValue::UnicodeStringLiteral(s)
            | AstValue::NationalStringLiteral(s) => self.normalize_string(s.clone()),
            AstValue::QuoteDelimitedStringLiteral(s)
            | AstValue::NationalQuoteDelimitedStringLiteral(s) => {
                self.normalize_string(s.value.clone())
            }
            AstValue::HexStringLiteral(s) => Value::Bytes(hex_decode(s)?),
            AstValue::Boolean(v) => Value::Bool(*v),
            AstValue::Null => Value::Null,
            AstValue::Placeholder(text) => {
                if self.defer_binds {
                    return self.bind_placeholder_slot(text);
                }
                let value = self.bind_value_for_placeholder(text)?;
                let declared = crate::frontend::bind::BindLayout::decode_internal(text)
                    .and_then(|id| self.layout.occurrence(id))
                    .and_then(|occurrence| self.layout.declared_type(occurrence.slot as usize));
                if declared.is_none() && self.config.dialect() == Dialect::MySql {
                    let ty = trixdb_ir::mysql::Ty::of_value(&value);
                    let literal = typed_bind(value, declared);
                    return Ok(BoundExpr::scalar(
                        trixdb_ir::expr::ScalarFunc::MySql(trixdb_ir::mysql::Call::new(
                            trixdb_ir::mysql::Func::SystemVariable,
                            ty,
                        )),
                        vec![literal],
                    ));
                }
                return Ok(self.frontend.bind_value(value, declared));
            }
            other => {
                return Err(DbError::Unsupported(format!(
                    "unsupported literal `{other}`"
                )));
            }
        };
        Ok(BoundExpr::literal(value))
    }

    fn normalize_string(&self, value: String) -> Value {
        if self.config.empty_string_as_null() && value.is_empty() {
            Value::Null
        } else {
            Value::Varchar(value)
        }
    }

    fn bind_placeholder_slot(&self, text: &str) -> Result<BoundExpr, DbError> {
        let id = crate::frontend::bind::BindLayout::decode_internal(text).ok_or_else(|| {
            DbError::Internal(format!(
                "placeholder `{text}` was not assigned a lexical occurrence at parse time"
            ))
        })?;
        let occurrence = self.layout.occurrence(id).ok_or_else(|| {
            DbError::Internal(format!("unknown bind occurrence id {id} in this statement"))
        })?;
        let index = occurrence.slot as usize;
        if self.layout.value_typed
            && self.layout.declared_type(index).is_none()
            && self.config.dialect() == Dialect::MySql
            && let Some(value) = self.binds.get(index)
        {
            // The slot stands for a value of this exact MySQL type, built as
            // the literal path builds it; the caller keys the plan by it.
            let slot = BoundExpr::bind_slot(index, BoundExpr::literal(value.clone()).data_type());
            return Ok(BoundExpr::scalar(
                trixdb_ir::expr::ScalarFunc::MySql(trixdb_ir::mysql::Call::new(
                    trixdb_ir::mysql::Func::SystemVariable,
                    trixdb_ir::mysql::Ty::of_value(value),
                )),
                vec![slot],
            ));
        }
        let data_type = self
            .layout
            .declared_type(index)
            .cloned()
            .unwrap_or(DataType::Varchar { max_len: None });
        Ok(BoundExpr::bind_slot(index, data_type))
    }

    fn bind_value_for_placeholder(&mut self, text: &str) -> Result<Value, DbError> {
        let id = crate::frontend::bind::BindLayout::decode_internal(text).ok_or_else(|| {
            DbError::Internal(format!(
                "placeholder `{text}` was not assigned a lexical occurrence at parse time"
            ))
        })?;
        let occurrence = self.layout.occurrence(id).ok_or_else(|| {
            DbError::Internal(format!("unknown bind occurrence id {id} in this statement"))
        })?;
        let index = occurrence.slot as usize;
        let Some(value) = self.binds.get(index) else {
            let label = match &occurrence.label {
                crate::frontend::bind::BindLabel::Numbered(number) => format!(":{number}"),
                crate::frontend::bind::BindLabel::Named { spelling, .. } => spelling.clone(),
                crate::frontend::bind::BindLabel::Anonymous => "?".to_string(),
            };
            return Err(DbError::TypeMismatch(format!(
                "bind `{label}` requires value at index {index}, but only {} values were supplied",
                self.binds.len()
            )));
        };
        Ok(match value {
            Value::Varchar(s) if self.config.empty_string_as_null() && s.is_empty() => Value::Null,
            other => other.clone(),
        })
    }

    /// `wrap_connect_by` adds a hidden column named by each path expression.
    fn hierarchy_column(&self, expr: &Expr, scope: &Scope) -> Result<BoundExpr, DbError> {
        let index = scope
            .resolve(None, &expr.to_string())
            .map_err(|_| DbError::Rule(trixdb_core::Rule::HierarchyFunctionWithoutConnectBy))?;
        Ok(BoundExpr::column(
            index,
            scope.columns[index].data_type.clone(),
            scope.columns[index].declared.clone(),
        ))
    }

    fn is_ordered_aggregate(&self, name: &str) -> bool {
        self.frontend.is_ordered_aggregate(name)
    }

    fn bind_ordered_aggregate(
        &mut self,
        function: &sqlparser::ast::Function,
        name: &str,
        scope: &Scope,
    ) -> Result<AggregateSpec, DbError> {
        let frontend = self.frontend;
        frontend.lower_ordered_aggregate(self, function, name, scope)
    }

    /// Read the `WINDOW` clause of a query block. A definition may build
    /// on another.
    pub fn define_windows(
        &mut self,
        definitions: &[sqlparser::ast::NamedWindowDefinition],
    ) -> Result<(), DbError> {
        use sqlparser::ast::{NamedWindowDefinition, NamedWindowExpr, WindowSpec as Spec};
        use trixdb_core::NamedWindowFault as Fault;

        let mut open: Vec<(String, Spec)> = Vec::with_capacity(definitions.len());
        for NamedWindowDefinition(name, definition) in definitions {
            let name = self.frontend.normalize_ident(name);
            if open.iter().any(|(other, _)| *other == name) {
                return Err(window_fault(Fault::Duplicate, &name));
            }
            let spec = match definition {
                NamedWindowExpr::WindowSpec(spec) => spec.clone(),
                NamedWindowExpr::NamedWindow(base) => Spec {
                    window_name: Some(base.clone()),
                    partition_by: Vec::new(),
                    order_by: Vec::new(),
                    window_frame: None,
                },
            };
            open.push((name, spec));
        }
        self.named_windows.clear();
        if !self.config.semantics().windows_refer_ahead {
            for (name, spec) in open {
                let complete = self.complete_window(&spec)?.into_owned();
                self.named_windows.push((name, complete));
            }
            return Ok(());
        }
        while !open.is_empty() {
            let waiting: Vec<String> = open.iter().map(|(name, _)| name.clone()).collect();
            let mut rest = Vec::new();
            for (name, spec) in open {
                let base = spec
                    .window_name
                    .as_ref()
                    .map(|base| self.frontend.normalize_ident(base));
                if base.is_some_and(|base| waiting.contains(&base)) {
                    rest.push((name, spec));
                } else {
                    let complete = self.complete_window(&spec)?.into_owned();
                    self.named_windows.push((name, complete));
                }
            }
            if rest.len() == waiting.len() {
                return Err(window_fault(Fault::Circular, &waiting[0]));
            }
            open = rest;
        }
        Ok(())
    }

    fn named_window(&self, name: &Ident) -> Result<sqlparser::ast::WindowSpec, DbError> {
        let name = self.frontend.normalize_ident(name);
        self.named_windows
            .iter()
            .find(|(defined, _)| *defined == name)
            .map(|(_, spec)| spec.clone())
            .ok_or_else(|| window_fault(trixdb_core::NamedWindowFault::Undefined, &name))
    }

    /// `spec` with what it takes from the window it names.
    fn complete_window<'s>(
        &self,
        spec: &'s sqlparser::ast::WindowSpec,
    ) -> Result<std::borrow::Cow<'s, sqlparser::ast::WindowSpec>, DbError> {
        use trixdb_core::NamedWindowFault as Fault;
        let Some(name) = &spec.window_name else {
            return Ok(std::borrow::Cow::Borrowed(spec));
        };
        let base = self.named_window(name)?;
        let fault = |fault| Err(window_fault(fault, &self.frontend.normalize_ident(name)));
        if !spec.partition_by.is_empty() {
            return fault(Fault::Partitioned);
        }
        if !spec.order_by.is_empty() && !base.order_by.is_empty() {
            return fault(Fault::Ordered);
        }
        if base.window_frame.is_some() {
            return fault(Fault::Framed);
        }
        Ok(std::borrow::Cow::Owned(sqlparser::ast::WindowSpec {
            window_name: None,
            partition_by: base.partition_by,
            order_by: if spec.order_by.is_empty() {
                base.order_by
            } else {
                spec.order_by.clone()
            },
            window_frame: spec.window_frame.clone(),
        }))
    }

    /// One bound of a frame. A `RANGE` offset becomes the order key it
    /// reaches, so that the vendor's own arithmetic decides what it means.
    fn frame_bound(
        &mut self,
        bound: &sqlparser::ast::WindowFrameBound,
        units: FrameUnits,
        order: &[sqlparser::ast::OrderByExpr],
        scope: &Scope,
    ) -> Result<FrameBound, DbError> {
        use sqlparser::ast::WindowFrameBound;
        let invalid =
            |fault: WindowFrameFault| DbError::Rule(trixdb_core::Rule::WindowFrame(fault));
        let (offset, preceding) = match bound {
            WindowFrameBound::CurrentRow => return Ok(FrameBound::CurrentRow),
            WindowFrameBound::Preceding(None) => return Ok(FrameBound::UnboundedPreceding),
            WindowFrameBound::Following(None) => return Ok(FrameBound::UnboundedFollowing),
            WindowFrameBound::Preceding(Some(offset)) => (&**offset, true),
            WindowFrameBound::Following(Some(offset)) => (&**offset, false),
        };
        let constant = match offset {
            Expr::Interval(interval) => &*interval.value,
            offset => offset,
        };
        // The bounds of successive rows only move forward if the offset is the
        // same for all of them.
        let value = self
            .bind(constant, &Scope::default())?
            .eval(&trixdb_core::Row::new(Vec::new()))?;
        if value.is_null() {
            return Err(invalid(WindowFrameFault::Offset));
        }
        let negative = matches!(value_to_i64(&value, "window frame"), Ok(value) if value < 0);
        if negative {
            return Err(invalid(WindowFrameFault::Offset));
        }
        if units != FrameUnits::Range {
            let count = u64::try_from(value_to_i64(&value, "window frame")?)
                .map_err(|_| invalid(WindowFrameFault::Offset))?;
            return Ok(if preceding {
                FrameBound::Preceding(count)
            } else {
                FrameBound::Following(count)
            });
        }
        let [key] = order else {
            return Err(invalid(WindowFrameFault::OrderKeys));
        };
        let backwards = preceding != (key.options.asc == Some(false));
        let reached = Expr::BinaryOp {
            left: Box::new(Expr::Nested(Box::new(key.expr.clone()))),
            op: if backwards {
                BinaryOperator::Minus
            } else {
                BinaryOperator::Plus
            },
            right: Box::new(match offset {
                Expr::Interval(_) => offset.clone(),
                offset => Expr::Nested(Box::new(offset.clone())),
            }),
        };
        let key_type = self.bind(&key.expr, scope)?.data_type();
        if !(key_type.is_temporal()
            || key_type == DataType::Int64
            || key_type.is_float()
            || key_type.is_decimal())
        {
            return Err(invalid(WindowFrameFault::OrderKeyType));
        }
        Ok(FrameBound::Key(Box::new(self.bind(&reached, scope)?)))
    }

    /// Bind `f(args) OVER (...)`: the call is recorded and replaced by the
    /// column the window operator appends for it.
    fn bind_window(
        &mut self,
        function: &sqlparser::ast::Function,
        name: &str,
        over: &sqlparser::ast::WindowType,
        scope: &Scope,
    ) -> Result<BoundExpr, DbError> {
        use sqlparser::ast::{WindowFrameBound, WindowFrameUnits, WindowType};

        let Some((base, mut windows)) = self.windows.take() else {
            return Err(DbError::Rule(trixdb_core::Rule::WindowNotAllowed(
                name.to_string(),
            )));
        };
        let spec = match over {
            WindowType::NamedWindow(name) => std::borrow::Cow::Owned(self.named_window(name)?),
            WindowType::WindowSpec(spec) => self.complete_window(spec)?,
        };
        let spec = &*spec;
        let semantics = self.config.semantics();
        if function.filter.is_some() {
            return Err(DbError::Unsupported(
                "FILTER with OVER is not supported".into(),
            ));
        }
        let ignore_nulls = match &function.null_treatment {
            Some(sqlparser::ast::NullTreatment::IgnoreNulls) => {
                if !semantics.extended_windows {
                    return Err(DbError::Unsupported("IGNORE NULLS".into()));
                }
                true
            }
            _ => false,
        };
        let distinct = matches!(
            &function.args,
            FunctionArguments::List(list)
                if matches!(list.duplicate_treatment, Some(sqlparser::ast::DuplicateTreatment::Distinct))
        );
        if distinct && !semantics.extended_windows {
            return Err(DbError::Unsupported(
                "<window function>(DISTINCT ..)".into(),
            ));
        }
        // Windows do not nest: `self.windows` stays taken while the operands
        // bind, so an inner OVER fails above.
        let wildcard = function_arg_is_wildcard(function);
        let ordered = self
            .is_ordered_aggregate(name)
            .then(|| self.bind_ordered_aggregate(function, name, scope))
            .transpose()?;
        let mut args = match ordered {
            Some(_) => Vec::new(),
            None => self.arguments(function, scope)?,
        };
        if wildcard {
            args.clear();
        }
        let partition = spec
            .partition_by
            .iter()
            .map(|e| self.bind(e, scope))
            .collect::<Result<Vec<_>, _>>()?;
        let order = spec
            .order_by
            .iter()
            .map(|key| {
                let desc = key.options.asc == Some(false);
                Ok(WindowOrderKey {
                    expr: self.bind(&key.expr, scope)?,
                    desc,
                    nulls_first: key
                        .options
                        .nulls_first
                        .unwrap_or_else(|| self.config.semantics().nulls_first(desc)),
                })
            })
            .collect::<Result<Vec<_>, DbError>>()?;

        let invalid =
            |fault: WindowFrameFault| DbError::Rule(trixdb_core::Rule::WindowFrame(fault));
        let frame = match &spec.window_frame {
            None => None,
            Some(_) if order.is_empty() && semantics.windows_need_order => {
                return Err(invalid(WindowFrameFault::Unordered));
            }
            Some(frame) => {
                let units = match frame.units {
                    WindowFrameUnits::Rows => FrameUnits::Rows,
                    WindowFrameUnits::Range => FrameUnits::Range,
                    WindowFrameUnits::Groups if semantics.extended_windows => FrameUnits::Groups,
                    WindowFrameUnits::Groups => {
                        return Err(DbError::Unsupported("GROUPS".into()));
                    }
                };
                let current = WindowFrameBound::CurrentRow;
                let end = frame.end_bound.as_ref().unwrap_or(&current);
                // The places a bound can name, in frame order.
                let place = |bound: &WindowFrameBound| match bound {
                    WindowFrameBound::Preceding(None) => -2,
                    WindowFrameBound::Preceding(Some(_)) => -1,
                    WindowFrameBound::CurrentRow => 0,
                    WindowFrameBound::Following(Some(_)) => 1,
                    WindowFrameBound::Following(None) => 2,
                };
                if frame.end_bound.is_none()
                    && matches!(frame.start_bound, WindowFrameBound::Following(_))
                {
                    return Err(invalid(WindowFrameFault::LoneFollowing));
                }
                if matches!(frame.start_bound, WindowFrameBound::Following(None)) {
                    return Err(invalid(WindowFrameFault::StartsAtEnd));
                }
                if matches!(end, WindowFrameBound::Preceding(None)) {
                    return Err(invalid(WindowFrameFault::EndsAtStart));
                }
                if place(&frame.start_bound) > place(end) {
                    return Err(invalid(WindowFrameFault::Reversed));
                }
                Some(WindowFrame {
                    units,
                    start: self.frame_bound(&frame.start_bound, units, &spec.order_by, scope)?,
                    end: self.frame_bound(end, units, &spec.order_by, scope)?,
                })
            }
        };

        if let Some(aggregate) = ordered {
            if aggregate.ordered.is_some() && (!order.is_empty() || frame.is_some()) {
                return Err(DbError::Rule(trixdb_core::Rule::WindowOrderNotAllowed));
            }
            let data_type = BoundExpr::aggregate(aggregate.clone()).data_type();
            let index = base + windows.len();
            windows.push(WindowSpec {
                func: WindowFunc::Aggregate(Box::new(aggregate)),
                args: Vec::new(),
                partition,
                order,
                frame,
                ignore_nulls,
                data_type: data_type.clone(),
            });
            self.windows = Some((base, windows));
            return Ok(BoundExpr::column(index, data_type, String::new()));
        }
        let arity = |accepted: bool| -> Result<(), DbError> {
            if accepted {
                Ok(())
            } else {
                Err(DbError::Rule(trixdb_core::Rule::FunctionArgumentCount(
                    name.to_string(),
                )))
            }
        };
        let def = self.frontend.builtin(name);
        let (func, data_type) = match def.map(|def| (def, def.kind)) {
            Some((_, Builtin::Aggregate(func))) => {
                arity((usize::from(!wildcard)..=1).contains(&args.len()))?;
                let aggregate = AggregateSpec {
                    func,
                    arg: args.first().cloned().map(Box::new),
                    distinct,
                    ordered: None,
                };
                let data_type = BoundExpr::aggregate(aggregate.clone()).data_type();
                (WindowFunc::Aggregate(Box::new(aggregate)), data_type)
            }
            Some((def, Builtin::Window(kind))) => {
                arity(def.signature().accepts_count(args.len()))?;
                if semantics.windows_need_order && kind.needs_order() && order.is_empty() {
                    return Err(DbError::Rule(trixdb_core::Rule::WindowRequiresOrder(
                        name.to_string(),
                    )));
                }
                (
                    kind.func(),
                    match kind.data_type(args.first().map(BoundExpr::data_type)) {
                        DataType::Float64
                            if kind.is_fraction()
                                && self.config.semantics().exact_window_fractions =>
                        {
                            DataType::number()
                        }
                        data_type => data_type,
                    },
                )
            }
            _ => {
                return Err(DbError::Unsupported(format!(
                    "window function `{name}` is not supported"
                )));
            }
        };
        let index = base + windows.len();
        windows.push(WindowSpec {
            func,
            args,
            partition,
            order,
            frame,
            ignore_nulls,
            data_type: data_type.clone(),
        });
        self.windows = Some((base, windows));
        Ok(BoundExpr::column(index, data_type, String::new()))
    }

    fn bind_function(
        &mut self,
        function: &sqlparser::ast::Function,
        scope: &Scope,
    ) -> Result<BoundExpr, DbError> {
        let Some(name_part) = function.name.0.last().and_then(|part| part.as_ident()) else {
            return Err(DbError::Unsupported("dynamic function name".into()));
        };
        // Function names are case-insensitive keywords in both dialects. In
        // particular, MySQL-style lower-case identifier folding must not make
        // built-in functions unreachable.
        let name = name_part.value.to_uppercase();
        if let Some(over) = &function.over {
            return self.bind_window(function, &name, over, scope);
        }

        let def = self.frontend.builtin(&name);
        if let Some(def) = def
            && let Builtin::Aggregate(func) = def.kind
        {
            let mut args = self.arguments(function, scope)?;
            let wildcard = function_arg_is_wildcard(function);
            if wildcard {
                if func != AggregateFunc::Count {
                    return Err(DbError::TypeMismatch(format!(
                        "{name}(*) is only valid for COUNT"
                    )));
                }
                args.clear();
            }
            if !def.signature().accepts_count(args.len()) {
                return Err(DbError::TypeMismatch(format!(
                    "{name} expects {} argument(s), got {}",
                    def.max_args,
                    args.len()
                )));
            }
            let distinct = matches!(
                &function.args,
                FunctionArguments::List(list)
                    if matches!(list.duplicate_treatment, Some(sqlparser::ast::DuplicateTreatment::Distinct))
            );
            return Ok(BoundExpr::aggregate(AggregateSpec {
                func,
                arg: args.pop().map(Box::new),
                distinct,
                ordered: None,
            }));
        }

        if self.is_ordered_aggregate(&name) {
            return Ok(BoundExpr::aggregate(
                self.bind_ordered_aggregate(function, &name, scope)?,
            ));
        }

        let args = self.arguments(function, scope)?;
        let Some(def) = def else {
            return Err(DbError::Unsupported(format!(
                "unsupported scalar function `{name}`"
            )));
        };
        if !def.signature().accepts_count(args.len()) {
            return Err(DbError::TypeMismatch(format!(
                "wrong number of arguments to `{name}`"
            )));
        }
        match def.kind {
            Builtin::StatementTimestamp => Ok(self.statement_timestamp()),
            Builtin::Scalar(func) => Ok(BoundExpr::scalar(func, args)),
            Builtin::Aggregate(_) | Builtin::Window(_) => Err(DbError::Unsupported(format!(
                "unsupported scalar function `{name}`"
            ))),
            Builtin::Nvl2 => {
                let mut iter = args.into_iter();
                let target = iter.next().expect("arity checked");
                let if_not_null = iter.next().expect("arity checked");
                let if_null = iter.next().expect("arity checked");
                Ok(BoundExpr::case(
                    None,
                    vec![(BoundExpr::is_null(target, true), if_not_null)],
                    Some(Box::new(if_null)),
                ))
            }
            Builtin::If => {
                let mut iter = args.into_iter();
                let cond = iter.next().expect("arity checked");
                let then_expr = iter.next().expect("arity checked");
                let else_expr = iter.next().expect("arity checked");
                Ok(BoundExpr::case(
                    None,
                    vec![(cond, then_expr)],
                    Some(Box::new(else_expr)),
                ))
            }
        }
    }
}

impl LowerHost for Binder<'_> {
    fn bind(&mut self, expr: &Expr, scope: &Scope) -> Result<BoundExpr, DbError> {
        Binder::bind(self, expr, scope)
    }

    fn column_read(&self, index: usize, column: &ScopeColumn) -> BoundExpr {
        Binder::column_read(self, index, column)
    }

    fn grouping_index(&self, expr: &BoundExpr) -> Option<usize> {
        self.grouping_group_exprs
            .as_ref()?
            .iter()
            .position(|group| group.as_ref() == expr.as_ref())
    }

    fn grouping_is_rollup(&self) -> bool {
        self.grouping_is_rollup
    }

    fn session_value(&mut self, value: SessionValue) -> BoundExpr {
        use trixdb_ir::RuntimeSlot;
        let text = DataType::Varchar { max_len: None };
        let slot = |slot, data_type| BoundExpr::runtime_slot(slot, data_type);
        let literal = |text: String| BoundExpr::literal(Value::Varchar(text));
        match value {
            SessionValue::Clock => self.statement_timestamp(),
            SessionValue::ClockTruncated(precision) => self.truncated_timestamp(precision),
            SessionValue::UtcZonedClock => self.zoned_timestamp(false),
            SessionValue::SessionZonedClock => self.zoned_timestamp(true),
            SessionValue::LastInsertId => self.last_insert_id(),
            SessionValue::RowCount => self.previous_row_count(),
            SessionValue::FoundRows => slot(RuntimeSlot::FoundRows, DataType::Int64),
            SessionValue::ConnectionId => slot(RuntimeSlot::ConnectionId, DataType::Int64),
            SessionValue::UserName if self.capture_bind_slots => slot(RuntimeSlot::User, text),
            SessionValue::UserName => literal(self.config.user().to_string()),
            SessionValue::UserId if self.capture_bind_slots => {
                slot(RuntimeSlot::UserId, DataType::Int64)
            }
            SessionValue::UserId => BoundExpr::literal(Value::Int64(
                i64::try_from(self.config.user_id()).unwrap_or(i64::MAX),
            )),
            SessionValue::CurrentSchema if self.capture_bind_slots => {
                slot(RuntimeSlot::CurrentSchema, text)
            }
            SessionValue::CurrentSchema => literal(self.config.schema().to_string()),
            SessionValue::TimeZone if self.capture_bind_slots => {
                slot(RuntimeSlot::SessionTimeZone, text)
            }
            SessionValue::TimeZone => literal(match self.config.time_zone_region() {
                Some(region) => region.to_string(),
                None => {
                    let minutes = self.config.time_zone_minutes();
                    let sign = if minutes < 0 { '-' } else { '+' };
                    let minutes = minutes.unsigned_abs();
                    format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
                }
            }),
        }
    }

    fn strict_vendor(&self) -> bool {
        self.config.strict_vendor()
    }

    fn user_name(&self) -> &str {
        self.config.user()
    }

    fn schema_name(&self) -> &str {
        self.config.schema()
    }

    fn selected_schema(&self) -> Option<&str> {
        self.config.selected_schema()
    }

    fn defining(&self) -> bool {
        self.slot_definition_values
    }

    fn baked_instant(&mut self) -> i64 {
        self.template_uncacheable = true;
        self.statement_instant
    }

    fn mark_unreusable(&mut self) {
        self.template_uncacheable = true;
    }

    fn system_variable(&mut self, name: &str) -> Result<Value, DbError> {
        // The session's value is read now, so the plan is not reusable; a
        // column default keys its cache by the value instead.
        self.template_uncacheable |= !self.slot_definition_values;
        self.config.system_variable(name)
    }

    fn mysql(&self) -> &trixdb_ir::mysql::Settings {
        self.config.mysql()
    }

    fn user_variables(&self) -> &trixdb_ir::mysql::UserVariables {
        self.config.user_variables()
    }

    fn full_text(
        &mut self,
        mode: trixdb_ir::mysql::MatchMode,
        args: Vec<BoundExpr>,
        scope: &Scope,
    ) -> Result<BoundExpr, DbError> {
        let not_found = || DbError::Rule(trixdb_core::Rule::FulltextIndexMissing);
        // `args` is the query followed by the named columns.
        if args.len() < 2 {
            return Err(not_found());
        }
        let mut slots = Vec::with_capacity(args.len() - 1);
        for expr in &args[1..] {
            let ExprKind::Column { index, .. } = expr.node() else {
                return Err(not_found());
            };
            slots.push(*index);
        }
        let index = scope
            .fulltext_indexes
            .iter()
            .find(|index| {
                if index.columns.len() != slots.len() {
                    return false;
                }
                let mut have = index.columns.clone();
                let mut wanted = slots.clone();
                have.sort_unstable();
                wanted.sort_unstable();
                have == wanted
            })
            .ok_or_else(not_found)?;
        let mut ordered = Vec::with_capacity(args.len());
        ordered.push(args[0].clone());
        for &slot in &index.columns {
            let position = slots
                .iter()
                .position(|candidate| *candidate == slot)
                .ok_or_else(not_found)?;
            ordered.push(args[position + 1].clone());
        }
        let call = trixdb_ir::mysql::Call::new(
            trixdb_ir::mysql::Func::Match {
                mode,
                table: index.table_id,
                index: index.index_id,
            },
            trixdb_ir::mysql::Ty::DOUBLE,
        );
        Ok(BoundExpr::scalar(ScalarFunc::MySql(call), ordered))
    }

    fn prior(&mut self, inner: &Expr) -> Result<BoundExpr, DbError> {
        // Clearing the scope while binding the operand makes a nested PRIOR
        // fail instead of shifting twice.
        let Some((prior_scope, shift)) = self.prior_scope.take() else {
            return Err(DbError::Unsupported(
                "PRIOR cannot be nested and is only valid inside a CONNECT BY condition".into(),
            ));
        };
        let bound = Binder::bind(self, inner, &prior_scope);
        self.prior_scope = Some((prior_scope, shift));
        shift_bound_columns(&bound?, shift)
    }

    fn hierarchy_column(&self, written: &Expr, scope: &Scope) -> Result<BoundExpr, DbError> {
        Binder::hierarchy_column(self, written, scope)
    }

    fn date_format(&self) -> Option<&str> {
        self.config.date_format()
    }

    fn timestamp_format(&self) -> Option<&str> {
        self.config.timestamp_format()
    }

    fn parameter(&self, name: &str) -> Option<&str> {
        self.config.display_parameter(name)
    }

    fn altered_parameter(&self, name: &str) -> Option<&str> {
        self.config.display_params().get(name).map(String::as_str)
    }

    fn release(&self) -> trixdb_core::Release {
        self.config.release()
    }

    fn time_zone(&self) -> String {
        match self.config.time_zone_region() {
            Some(region) => region.to_string(),
            None => {
                let minutes = self.config.time_zone_minutes();
                let sign = if minutes < 0 { '-' } else { '+' };
                let minutes = minutes.unsigned_abs();
                format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
            }
        }
    }
}

fn function_arg_is_wildcard(function: &sqlparser::ast::Function) -> bool {
    match &function.args {
        FunctionArguments::List(list) => list.args.iter().any(|arg| {
            matches!(
                arg,
                FunctionArg::Unnamed(FunctionArgExpr::Wildcard)
                    | FunctionArg::Unnamed(FunctionArgExpr::QualifiedWildcard(_))
            )
        }),
        _ => false,
    }
}

/// Conservative AST scan: true when the expression tree contains any
/// function call. The EXISTS capture uses it to decide whether rewriting a
/// projection to a constant is cardinality-safe — aggregate calls collapse
/// cardinality, and misclassifying a scalar call only forgoes a minor
/// optimization, never correctness.
pub fn ast_contains_function_call(expr: &Expr) -> bool {
    let mut found = false;
    let _ = walk::visit_expressions(expr, |e| {
        if matches!(e, Expr::Function(_)) {
            found = true;
        }
        std::ops::ControlFlow::<(), ()>::Continue(())
    });
    found
}

/// `INTERVAL '…' <field> [TO <field>]`.
fn interval_literal(interval: &sqlparser::ast::Interval) -> Result<Value, DbError> {
    use sqlparser::ast::DateTimeField as Field;
    let text = match interval.value.as_ref() {
        Expr::Value(value) => value.value.clone().into_string(),
        _ => None,
    }
    .ok_or_else(|| DbError::Unsupported("INTERVAL takes a string literal".into()))?;
    let count = |scale: i64| {
        text.trim()
            .parse::<i64>()
            .ok()
            .and_then(|v| v.checked_mul(scale))
            .ok_or_else(|| DbError::TypeMismatch(format!("invalid interval value `{text}`")))
    };
    let months = |scale: i64| {
        i32::try_from(count(scale)?)
            .map(Value::IntervalYm)
            .map_err(|_| DbError::TypeMismatch("interval out of range".into()))
    };
    match (&interval.leading_field, &interval.last_field) {
        (Some(Field::Year), Some(Field::Month)) => parse_interval_ym(&text).map(Value::IntervalYm),
        (Some(Field::Day), Some(Field::Second)) => parse_interval_ds(&text).map(Value::IntervalDs),
        (Some(Field::Year), None) => months(12),
        (Some(Field::Month), None) => months(1),
        (Some(Field::Day), None) => count(86_400_000_000).map(Value::IntervalDs),
        (Some(Field::Hour), None) => count(3_600_000_000).map(Value::IntervalDs),
        (Some(Field::Minute), None) => count(60_000_000).map(Value::IntervalDs),
        (Some(Field::Second), None) => count(1_000_000).map(Value::IntervalDs),
        _ => Err(DbError::Unsupported(
            "this INTERVAL qualifier is not supported".into(),
        )),
    }
}

/// The one parser-to-IR conversion for unary operators. Anything the engine
/// cannot evaluate is rejected here.
fn ir_unary_op(op: &sqlparser::ast::UnaryOperator) -> Result<UnaryOp, DbError> {
    use sqlparser::ast::UnaryOperator as P;
    Ok(match op {
        P::Minus => UnaryOp::Minus,
        P::Plus => UnaryOp::Plus,
        P::Not | P::BangNot => UnaryOp::Not,
        _ => {
            return Err(DbError::Unsupported(format!(
                "unsupported unary operator `{op}`"
            )));
        }
    })
}

/// The one parser-to-IR conversion for binary operators. Anything the engine
/// cannot evaluate is rejected here.
fn ir_binary_op(op: &BinaryOperator) -> Result<BinaryOp, DbError> {
    use BinaryOperator as P;
    Ok(match op {
        P::Eq => BinaryOp::Eq,
        P::NotEq => BinaryOp::NotEq,
        P::Lt => BinaryOp::Lt,
        P::LtEq => BinaryOp::LtEq,
        P::Gt => BinaryOp::Gt,
        P::GtEq => BinaryOp::GtEq,
        P::And => BinaryOp::And,
        P::Or => BinaryOp::Or,
        P::Plus => BinaryOp::Plus,
        P::Minus => BinaryOp::Minus,
        P::Multiply => BinaryOp::Multiply,
        P::Divide => BinaryOp::Divide,
        P::Modulo => BinaryOp::Modulo,
        P::StringConcat => BinaryOp::StringConcat,
        _ => {
            return Err(DbError::Unsupported(format!(
                "unsupported binary operator `{op}`"
            )));
        }
    })
}

/// Bind the `ORDER BY` keys and `LIMIT` of a MySQL `UPDATE`/`DELETE`.
#[allow(clippy::type_complexity)]
pub fn bind_order_limit(
    binder: &mut Binder<'_>,
    scope: &Scope,
    order_by: &[OrderByExpr],
    limit: Option<&Expr>,
) -> Result<(Vec<(BoundExpr, bool)>, Option<BoundExpr>), DbError> {
    let mut keys = Vec::new();
    for order in order_by {
        keys.push((
            binder.bind(&order.expr, scope)?,
            order.options.asc == Some(false),
        ));
    }
    let limit = limit.map(|expr| binder.bind(expr, scope)).transpose()?;
    Ok((keys, limit))
}

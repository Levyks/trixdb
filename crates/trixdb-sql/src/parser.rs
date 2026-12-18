//! SQL statement splitting, sqlparser integration, and Oracle clause extensions.

use crate::dialect::BindConfigExt as _;
use std::sync::Arc;

use sqlparser::ast::Statement;
use trixdb_core::DbError;

use trixdb_catalog::{CatalogState, DefinitionKey, ViewDef};
use trixdb_compiler_port::schema::Partitioning;
use trixdb_core::sqltext::skip_leading_comments;
use trixdb_core::{Dialect, Language};
pub(crate) use trixdb_dialect_oracle::statement::StatementExtension;
use trixdb_frontend_support::bind::BindLayout;
use trixdb_frontend_support::classify::{Classification, Effects};

use std::borrow::Cow;

use crate::dialect::{BindConfig, DialectSemantics, Frontend};
use sqlparser::ast::{
    BinaryOperator, DataType as AstDataType, Expr, Ident, ObjectName, Query, TableFactor,
};
use trixdb_frontend_support::ddl::{ColumnChange, ColumnSpec, ConstraintSpec};
use trixdb_frontend_support::expr_bind::FrontendOps;
use trixdb_frontend_support::lower::{LowerHost, RelationShapes};
use trixdb_frontend_support::script::ProceduralEntry;
use trixdb_ir::Scope;
use trixdb_ir::expr::{AggregateSpec, BoundExpr, BuiltinDef};

#[derive(Debug, Clone)]
pub struct ParsedStatement {
    pub statement: Statement,
    pub partition_clause: Option<Partitioning>,
    /// Immutable original source text as sent (after leading comments), never
    /// rewritten or reconstructed from a formatted AST (G14.C).
    pub original_sql: Arc<str>,
    /// Lexical bind-slot assignment fixed at parse time. Every placeholder
    /// occurrence in `statement` is an internal occurrence token resolvable
    /// through this layout; slots can never depend on visitation order.
    pub bind_layout: BindLayout,
    /// Set for the account and session statements sqlparser cannot read;
    /// `statement` is then a placeholder that nothing executes.
    pub account: Option<Box<trixdb_dialect_oracle::account::AccountStatement>>,
    /// Seconds specified in Oracle `FOR UPDATE ... WAIT <n>`.
    pub for_update_wait: Option<u64>,
    /// Set for Oracle statements sqlparser cannot represent; `statement` is
    /// then a placeholder that nothing executes.
    pub extension: Option<Box<StatementExtension>>,
    /// Set for MySQL statements sqlparser cannot represent.
    pub command: Option<Box<trixdb_dialect_mysql::command::MysqlCommand>>,
    /// MySQL `CREATE VIEW ... WITH [CASCADED | LOCAL] CHECK OPTION` suffix.
    pub view_check_option: Option<trixdb_catalog::ViewCheckOption>,
    /// Oracle `CREATE TABLE` clauses the sqlparser AST has no place for.
    pub create_hints: trixdb_dialect_oracle::ddl::OracleCreateHints,
    /// What the statement is, classified once by its frontend.
    pub(crate) class: Classification,
}

/// The parsed query of a stored view.
pub(crate) fn view_statement(
    catalog: &CatalogState,
    view: &ViewDef,
) -> Result<Arc<ParsedStatement>, DbError> {
    let key = DefinitionKey::View {
        id: view.id,
        version: view.definition_version,
    };
    catalog.definitions().get_or_try_init(key, || {
        parse_statement(&view.query_sql, view.creation.source_language())
    })
}

impl ParsedStatement {
    /// A statement the MySQL frontend read from `source`.
    pub(crate) fn of_mysql(
        parsed: trixdb_dialect_mysql::statement::MysqlStatement,
        source: Arc<str>,
    ) -> Self {
        Self {
            statement: parsed.statement,
            partition_clause: parsed.partition_clause,
            original_sql: source,
            bind_layout: parsed.bind_layout,
            account: None,
            for_update_wait: None,
            extension: None,
            command: parsed.command,
            view_check_option: parsed.view_check_option,
            create_hints: Default::default(),
            class: parsed.class,
        }
    }

    pub fn is_ddl(&self) -> bool {
        self.class.ddl
    }

    /// Whether the statement defines or drops a session-local temporary table.
    pub fn is_temporary_ddl(&self) -> bool {
        self.class.temporary_ddl
    }

    /// Whether the statement controls transaction boundaries (`COMMIT`, `ROLLBACK`,
    /// `START TRANSACTION`, `SET TRANSACTION`, `SAVEPOINT`, `RELEASE SAVEPOINT`).
    pub fn is_tx_control(&self) -> bool {
        self.class.tx_control
    }

    /// Whether the statement mutates session-wide state (`USE`, `SET autocommit`, `ALTER SESSION`).
    pub fn is_session_state(&self) -> bool {
        self.class.session_state
    }

    /// Whether the statement asks for the rows it writes.
    pub fn has_returning(&self) -> bool {
        self.class.returning
    }

    /// Whether the statement reports a row count.
    pub fn is_dml(&self) -> bool {
        self.class.dml
    }

    /// What the statement can do: reads, writes, definition changes, sequence
    /// allocation, row locks and code it may run. Computed once.
    pub fn effects(&self) -> Effects {
        self.class.effects
    }
}

/// Compile one statement's text with the frontend of `dialect` (G14.B). The
/// closed dispatch happens once, here.
pub fn parse_statement(
    sql: &str,
    language: impl Into<Language>,
) -> Result<ParsedStatement, DbError> {
    let language = language.into();
    #[cfg(feature = "test-support")]
    trixdb_ir::expr::work::parsed();
    let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Parse);
    let sql = skip_leading_comments(sql);
    let original_sql: Arc<str> = Arc::from(sql);
    Ok(
        match Frontend::configured(language.dialect, false, language.modes) {
            crate::dialect::Frontend::Oracle(_) => {
                let parsed = trixdb_dialect_oracle::statement::parse(sql, language.release)?;
                ParsedStatement {
                    statement: parsed.statement,
                    partition_clause: parsed.partition_clause,
                    original_sql,
                    bind_layout: parsed.bind_layout,
                    account: parsed.account,
                    for_update_wait: parsed.for_update_wait,
                    extension: parsed.extension,
                    command: None,
                    view_check_option: None,
                    create_hints: parsed.create_hints,
                    class: parsed.class,
                }
            }
            crate::dialect::Frontend::MySql(_, modes) => ParsedStatement::of_mysql(
                trixdb_dialect_mysql::statement::parse(sql, modes)?,
                original_sql,
            ),
        },
    )
}

impl Frontend {
    /// The `sqlparser` grammar and tokenizer of this frontend.
    pub fn grammar(&self) -> &'static dyn sqlparser::dialect::Dialect {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::grammar_dialect(),
            Self::MySql(_, modes) => trixdb_dialect_mysql::grammar_dialect(*modes),
        }
    }

    pub fn semantics(&self) -> DialectSemantics {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::SEMANTICS,
            Self::MySql(..) => trixdb_dialect_mysql::SEMANTICS,
        }
    }

    pub fn diagnose(&self, fault: &trixdb_core::Fault) -> trixdb_core::Diagnostic {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::render(fault, &Default::default()),
            Self::MySql(..) => trixdb_dialect_mysql::render(fault, &Default::default()),
        }
    }

    /// Frontend-owned identifier resolution key (G14.B).
    pub fn normalize_ident(&self, ident: &Ident) -> String {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::naming::normalize_ident(ident),
            Self::MySql(..) => trixdb_dialect_mysql::naming::normalize_ident(ident),
        }
    }

    /// Frontend-owned folding of an already textual unquoted name.
    pub fn fold_unquoted(&self, name: &str) -> String {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::naming::fold_unquoted(name),
            Self::MySql(..) => trixdb_dialect_mysql::naming::fold_unquoted(name),
        }
    }

    /// The normalized parts of a possibly qualified object name.
    pub fn object_name_parts(
        &self,
        name: &ObjectName,
    ) -> Result<Vec<String>, trixdb_core::DbError> {
        let mut out = Vec::new();
        for part in &name.0 {
            let Some(ident) = part.as_ident() else {
                return Err(trixdb_core::DbError::Unsupported(
                    "dynamic object name parts are not supported".into(),
                ));
            };
            out.push(self.normalize_ident(ident));
        }
        Ok(out)
    }

    /// Split an object name into `(schema, object)` with a session default.
    pub fn resolve_schema_name(&self, parts: &[String], default_schema: &str) -> (String, String) {
        match parts {
            [name] => (default_schema.to_string(), name.clone()),
            [schema, name] => (schema.clone(), name.clone()),
            _ => (
                default_schema.to_string(),
                parts.last().cloned().unwrap_or_default(),
            ),
        }
    }

    /// Parse one SELECT query into its frontend AST.
    pub fn parse_select_query(&self, sql: &str) -> Result<Query, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::statement::parse_select_query(sql),
            Self::MySql(_, modes) => {
                trixdb_dialect_mysql::statement::parse_select_query(sql, *modes)
            }
        }
    }

    /// Parse one scalar SQL expression with trailing-clause rejection.
    pub fn parse_scalar_expression(&self, sql: &str) -> Result<Expr, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::statement::parse_scalar_expression(sql),
            Self::MySql(_, modes) => {
                trixdb_dialect_mysql::statement::parse_scalar_expression(sql, *modes)
            }
        }
    }

    /// Resolve an upper-cased builtin function name of this frontend.
    pub fn builtin(&self, name: &str) -> Option<BuiltinDef> {
        if self.strict_vendor() && matches!(name, "UUID_V4" | "UUID_V7") {
            return None;
        }
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::lookup(name),
            Self::MySql(..) => trixdb_dialect_mysql::functions::lookup(name),
        }
    }

    /// Whether `name`, read without parentheses, is a statement or session
    /// value.
    pub fn is_system_value(&self, name: &str) -> bool {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::is_system_value(name),
            Self::MySql(..) => trixdb_dialect_mysql::functions::is_system_value(name),
        }
    }

    /// An unquoted name this frontend reads as a variable or a session value;
    /// `name` is its folded spelling.
    pub fn lower_identifier(
        &self,
        host: &mut dyn LowerHost,
        name: &str,
        scope: &Scope,
    ) -> Result<Option<BoundExpr>, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => Ok(trixdb_dialect_oracle::lower::identifier(host, name, scope)),
            Self::MySql(..) => trixdb_dialect_mysql::expression::identifier(host, name),
        }
    }

    /// The forms of `expr` this frontend lowers itself; `None` leaves it to
    /// the shared binder.
    pub fn lower_expression(
        &self,
        host: &mut dyn LowerHost,
        expr: &Expr,
        scope: &Scope,
    ) -> Result<Option<BoundExpr>, trixdb_core::DbError> {
        if let Expr::Function(function) = expr
            && let Some(ident) = function.name.0.last().and_then(|part| part.as_ident())
        {
            let name = ident.value.to_uppercase();
            if matches!(self, Self::MySql(..))
                && !trixdb_dialect_mysql::functions::is_known(&name)
                && trixdb_dialect_oracle::functions::is_known(&name)
            {
                return Err(DbError::Unsupported(format!(
                    "{name} does not exist in MySQL; it is Oracle syntax"
                )));
            }
        }
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::lower::expression(host, expr, scope),
            Self::MySql(..) => trixdb_dialect_mysql::expression::expression(host, expr, scope),
        }
    }

    /// An aggregate over an ordering, for a name
    /// [`Frontend::is_ordered_aggregate`] accepts.
    pub fn lower_ordered_aggregate(
        &self,
        host: &mut dyn LowerHost,
        function: &sqlparser::ast::Function,
        name: &str,
        scope: &Scope,
    ) -> Result<AggregateSpec, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => {
                trixdb_dialect_oracle::lower::ordered_aggregate(host, function, name, scope)
            }
            Self::MySql(..) => trixdb_dialect_mysql::aggregates::lower(host, function, name, scope),
        }
    }

    /// A bound node with the implicit conversions of this frontend.
    pub fn complete(&self, host: &dyn LowerHost, expr: BoundExpr) -> Result<BoundExpr, DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::typing::complete(host, expr),
            Self::MySql(..) => Ok(expr),
        }
    }

    /// The described type of an expression under this frontend's result rules.
    pub fn result_type(
        &self,
        expr: &BoundExpr,
        release: trixdb_core::Release,
    ) -> trixdb_core::DataType {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::typing::result_type(expr, release),
            Self::MySql(..) => expr.data_type(),
        }
    }

    /// A bound value under this frontend's variable typing rules.
    pub fn bind_value(
        &self,
        value: trixdb_core::Value,
        declared: Option<&trixdb_core::DataType>,
    ) -> BoundExpr {
        match self {
            Self::Oracle(_) => {
                if matches!(value, trixdb_core::Value::Varchar(_)) {
                    let ty = declared
                        .cloned()
                        .unwrap_or(trixdb_core::DataType::Varchar { max_len: None });
                    return BoundExpr::cast(BoundExpr::literal(value), ty);
                }
                trixdb_ir::expr::typed_bind(value, declared)
            }
            Self::MySql(..) => trixdb_ir::expr::typed_bind(value, declared),
        }
    }

    /// The rewrites this frontend applies to a query before binding.
    pub fn lower_query<'a>(
        &self,
        query: &'a Query,
        shapes: &dyn RelationShapes,
    ) -> Result<Cow<'a, Query>, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => {
                match trixdb_dialect_oracle::outer_join::lower_query(query, shapes)? {
                    Cow::Borrowed(query) => {
                        trixdb_dialect_oracle::rowid::lower_query(query, shapes)
                    }
                    Cow::Owned(joined) => Ok(Cow::Owned(
                        trixdb_dialect_oracle::rowid::lower_query(&joined, shapes)?.into_owned(),
                    )),
                }
            }
            Self::MySql(..) => Ok(Cow::Borrowed(query)),
        }
    }

    /// The derived table a table factor lowers to in this frontend.
    pub fn lower_table_factor(
        &self,
        factor: &TableFactor,
        shapes: &dyn RelationShapes,
    ) -> Result<Option<TableFactor>, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::pivot::lower(factor, shapes),
            Self::MySql(..) => Ok(None),
        }
    }

    /// What a column definition declares under this frontend.
    pub fn lower_column(
        &self,
        column: &sqlparser::ast::ColumnDef,
        hints: Option<&trixdb_dialect_oracle::ddl::OracleCreateHints>,
    ) -> Result<ColumnSpec, trixdb_core::DbError> {
        let spec = match self {
            Self::Oracle(_) => trixdb_dialect_oracle::table::column(column, hints),
            Self::MySql(..) => trixdb_dialect_mysql::table::column(column),
        }?;
        self.check_declared_type(spec.data_type.as_ref())?;
        Ok(spec)
    }

    /// What a table's option list declares under this frontend.
    pub fn table_options(
        &self,
        options: &sqlparser::ast::CreateTableOptions,
    ) -> Result<trixdb_compiler_port::schema::TableOptions, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => {
                if matches!(options, sqlparser::ast::CreateTableOptions::None) {
                    Ok(Default::default())
                } else {
                    Err(trixdb_core::DbError::Unsupported(
                        "table options are not supported in Oracle".into(),
                    ))
                }
            }
            Self::MySql(..) => trixdb_dialect_mysql::table_options::of_statement(options),
        }
    }

    /// What a table constraint declares under this frontend.
    pub fn lower_constraint(
        &self,
        constraint: &sqlparser::ast::TableConstraint,
    ) -> Result<ConstraintSpec, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::table::constraint(constraint),
            Self::MySql(..) => trixdb_dialect_mysql::table::constraint(constraint),
        }
    }

    /// What a change to an existing column declares under this frontend.
    pub fn lower_change(
        &self,
        column: &Ident,
        data_type: Option<&sqlparser::ast::DataType>,
        options: &[&sqlparser::ast::ColumnOption],
        default_on_null: bool,
    ) -> Result<ColumnChange, trixdb_core::DbError> {
        let change = match self {
            Self::Oracle(_) => trixdb_dialect_oracle::table::change(
                column,
                data_type,
                options.iter().copied(),
                default_on_null,
            ),
            Self::MySql(..) => trixdb_dialect_mysql::table::change(
                column,
                data_type,
                options.iter().copied(),
                default_on_null,
            ),
        }?;
        self.check_declared_type(change.data_type.as_ref())?;
        Ok(change)
    }

    /// Arithmetic this frontend gives dates; the operands are returned when
    /// the operator means what it says.
    pub fn temporal_arithmetic(
        &self,
        written: (&Expr, &Expr),
        op: &BinaryOperator,
        left: BoundExpr,
        right: BoundExpr,
    ) -> Result<BoundExpr, (BoundExpr, BoundExpr)> {
        match self {
            Self::Oracle(_) => {
                trixdb_dialect_oracle::lower::temporal_arithmetic(written, op, left, right)
            }
            Self::MySql(..) => Err((left, right)),
        }
    }

    /// Whether `name` is an aggregate over an ordering.
    pub fn is_ordered_aggregate(&self, name: &str) -> bool {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::is_ordered_aggregate(name),
            Self::MySql(..) => trixdb_dialect_mysql::functions::is_ordered_aggregate(name),
        }
    }

    /// The heading this frontend gives an unaliased expression written as
    /// `text`.
    pub fn expression_heading(
        &self,
        text: &str,
        layout: &trixdb_frontend_support::bind::BindLayout,
    ) -> String {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::headings::heading(text, layout),
            Self::MySql(..) => trixdb_dialect_mysql::naming::fold_unquoted(text),
        }
    }

    /// Whether a call of `name` may not repeat its result.
    pub fn is_nondeterministic_call(&self, name: &str) -> bool {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::is_nondeterministic_call(name),
            Self::MySql(..) => trixdb_dialect_mysql::functions::is_nondeterministic_call(name),
        }
    }

    /// The dictionary relation the normalized name `parts` resolve to under
    /// this frontend's naming rules.
    pub fn virtual_relation(
        &self,
        parts: &[String],
    ) -> Option<Box<dyn trixdb_catalog::VirtualRelation>> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::dictionary::relation(parts),
            Self::MySql(..) => trixdb_dialect_mysql::dictionary::relation(parts),
        }
    }

    /// The canonical type a declared column or cast type means.
    pub fn data_type(
        &self,
        ast: &sqlparser::ast::DataType,
    ) -> Result<trixdb_core::DataType, trixdb_core::DbError> {
        let data_type = match self {
            Self::Oracle(_) => trixdb_dialect_oracle::types::convert_data_type(ast),
            Self::MySql(..) => trixdb_dialect_mysql::types::convert_data_type(ast),
        }?;
        self.check_declared_type(Some(&data_type))?;
        Ok(data_type)
    }

    fn check_declared_type(
        &self,
        data_type: Option<&trixdb_core::DataType>,
    ) -> Result<(), DbError> {
        if self.strict_vendor() && matches!(data_type, Some(trixdb_core::DataType::Uuid)) {
            return Err(DbError::Unsupported(
                "UUID requires TrixDB extensions".into(),
            ));
        }
        Ok(())
    }

    /// The statements of a script, split by this frontend's lexical rules.
    pub fn split_statements(&self, sql: &str) -> Result<Vec<String>, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::script::split_statements(sql),
            Self::MySql(..) => trixdb_dialect_mysql::script::split_statements(sql),
        }
    }

    /// How `sql` enters the procedural language, if it does.
    pub fn procedural_entry<'a>(&self, sql: &'a str) -> Option<ProceduralEntry<'a>> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::script::procedural_entry(sql),
            Self::MySql(..) => None,
        }
    }

    /// Whether this frontend accepts its native account/session extension
    /// grammar.
    pub fn supports_account_statements(&self) -> bool {
        matches!(self, Self::Oracle(_))
    }

    /// Byte span of the first token naming the missing object in a stored SQL.
    pub fn source_span(&self, sql: &str, error: &trixdb_core::DbError) -> trixdb_core::Span {
        trixdb_frontend_support::origin::source_span(sql, self.grammar(), error)
    }
    /// Parse and cache one stored scalar expression in the catalog cache.
    pub fn cached_expression(
        &self,
        catalog: &trixdb_catalog::CatalogState,
        key: trixdb_catalog::DefinitionKey,
        sql: &str,
    ) -> Result<std::sync::Arc<Expr>, trixdb_core::DbError> {
        catalog
            .definitions()
            .get_or_try_init(key, || self.parse_scalar_expression(sql))
    }

    /// The written text of a stored expression, valid for this frontend.
    pub fn expression_text(&self, source: &str, name: Option<&str>, expr: &Expr) -> String {
        trixdb_frontend_support::stored_text::expression(
            source,
            name,
            expr,
            self.grammar(),
            &|text| self.parse_scalar_expression(text),
        )
    }

    /// The written text of a stored view query, valid for this frontend.
    pub fn view_query_text(&self, source: &str, query: &Query) -> String {
        trixdb_frontend_support::stored_text::view_query(source, query, self.grammar(), &|text| {
            self.parse_select_query(text)
        })
    }
}

impl FrontendOps for crate::dialect::Frontend {
    fn grammar(&self) -> &'static dyn sqlparser::dialect::Dialect {
        crate::dialect::Frontend::grammar(self)
    }

    fn semantics(&self) -> trixdb_ir::dialect::DialectSemantics {
        crate::dialect::Frontend::semantics(self)
    }

    fn diagnose(&self, fault: &trixdb_core::Fault) -> trixdb_core::Diagnostic {
        crate::dialect::Frontend::diagnose(self, fault)
    }

    fn normalize_ident(&self, ident: &sqlparser::ast::Ident) -> String {
        crate::dialect::Frontend::normalize_ident(self, ident)
    }

    fn fold_unquoted(&self, name: &str) -> String {
        crate::dialect::Frontend::fold_unquoted(self, name)
    }

    fn object_name_parts(&self, name: &sqlparser::ast::ObjectName) -> Result<Vec<String>, DbError> {
        crate::dialect::Frontend::object_name_parts(self, name)
    }

    fn resolve_schema_name(&self, parts: &[String], default_schema: &str) -> (String, String) {
        crate::dialect::Frontend::resolve_schema_name(self, parts, default_schema)
    }

    fn parse_select_query(&self, sql: &str) -> Result<sqlparser::ast::Query, DbError> {
        crate::dialect::Frontend::parse_select_query(self, sql)
    }

    fn parse_scalar_expression(&self, sql: &str) -> Result<Expr, DbError> {
        crate::dialect::Frontend::parse_scalar_expression(self, sql)
    }

    fn builtin(&self, name: &str) -> Option<BuiltinDef> {
        crate::dialect::Frontend::builtin(self, name)
    }

    fn is_system_value(&self, name: &str) -> bool {
        crate::dialect::Frontend::is_system_value(self, name)
    }

    fn lower_identifier(
        &self,
        host: &mut dyn LowerHost,
        name: &str,
        scope: &Scope,
    ) -> Result<Option<BoundExpr>, DbError> {
        crate::dialect::Frontend::lower_identifier(self, host, name, scope)
    }

    fn lower_expression(
        &self,
        host: &mut dyn LowerHost,
        expr: &Expr,
        scope: &Scope,
    ) -> Result<Option<BoundExpr>, DbError> {
        crate::dialect::Frontend::lower_expression(self, host, expr, scope)
    }

    fn lower_ordered_aggregate(
        &self,
        host: &mut dyn LowerHost,
        function: &sqlparser::ast::Function,
        name: &str,
        scope: &Scope,
    ) -> Result<AggregateSpec, DbError> {
        crate::dialect::Frontend::lower_ordered_aggregate(self, host, function, name, scope)
    }

    fn complete(&self, host: &dyn LowerHost, expr: BoundExpr) -> Result<BoundExpr, DbError> {
        crate::dialect::Frontend::complete(self, host, expr)
    }

    fn result_type(
        &self,
        expr: &BoundExpr,
        release: trixdb_core::Release,
    ) -> trixdb_core::DataType {
        crate::dialect::Frontend::result_type(self, expr, release)
    }

    fn bind_value(
        &self,
        value: trixdb_core::Value,
        declared: Option<&trixdb_core::DataType>,
    ) -> BoundExpr {
        crate::dialect::Frontend::bind_value(self, value, declared)
    }

    fn lower_query<'a>(
        &self,
        query: &'a sqlparser::ast::Query,
        shapes: &dyn RelationShapes,
    ) -> Result<Cow<'a, sqlparser::ast::Query>, DbError> {
        crate::dialect::Frontend::lower_query(self, query, shapes)
    }

    fn lower_table_factor(
        &self,
        factor: &sqlparser::ast::TableFactor,
        shapes: &dyn RelationShapes,
    ) -> Result<Option<sqlparser::ast::TableFactor>, DbError> {
        crate::dialect::Frontend::lower_table_factor(self, factor, shapes)
    }

    fn lower_column(
        &self,
        column: &sqlparser::ast::ColumnDef,
        hints: Option<&trixdb_frontend_support::ddl::OracleCreateHints>,
    ) -> Result<ColumnSpec, DbError> {
        crate::dialect::Frontend::lower_column(self, column, hints)
    }

    fn lower_constraint(
        &self,
        constraint: &sqlparser::ast::TableConstraint,
    ) -> Result<ConstraintSpec, DbError> {
        crate::dialect::Frontend::lower_constraint(self, constraint)
    }

    fn lower_change(
        &self,
        column: &Ident,
        data_type: Option<&AstDataType>,
        options: &[&sqlparser::ast::ColumnOption],
        default_on_null: bool,
    ) -> Result<ColumnChange, DbError> {
        crate::dialect::Frontend::lower_change(self, column, data_type, options, default_on_null)
    }

    fn table_options(
        &self,
        options: &sqlparser::ast::CreateTableOptions,
    ) -> Result<trixdb_compiler_port::schema::TableOptions, DbError> {
        crate::dialect::Frontend::table_options(self, options)
    }

    fn temporal_arithmetic(
        &self,
        written: (&Expr, &Expr),
        op: &BinaryOperator,
        left: BoundExpr,
        right: BoundExpr,
    ) -> Result<BoundExpr, (BoundExpr, BoundExpr)> {
        crate::dialect::Frontend::temporal_arithmetic(self, written, op, left, right)
    }

    fn is_ordered_aggregate(&self, name: &str) -> bool {
        crate::dialect::Frontend::is_ordered_aggregate(self, name)
    }

    fn expression_heading(
        &self,
        text: &str,
        layout: &trixdb_frontend_support::bind::BindLayout,
    ) -> String {
        crate::dialect::Frontend::expression_heading(self, text, layout)
    }

    fn is_nondeterministic_call(&self, name: &str) -> bool {
        crate::dialect::Frontend::is_nondeterministic_call(self, name)
    }

    fn virtual_relation(
        &self,
        parts: &[String],
    ) -> Option<Box<dyn trixdb_catalog::VirtualRelation>> {
        crate::dialect::Frontend::virtual_relation(self, parts)
    }

    fn data_type(&self, ast: &AstDataType) -> Result<trixdb_core::DataType, DbError> {
        crate::dialect::Frontend::data_type(self, ast)
    }

    fn split_statements(&self, sql: &str) -> Result<Vec<String>, DbError> {
        crate::dialect::Frontend::split_statements(self, sql)
    }

    fn procedural_entry<'a>(&self, sql: &'a str) -> Option<ProceduralEntry<'a>> {
        crate::dialect::Frontend::procedural_entry(self, sql)
    }

    fn supports_account_statements(&self) -> bool {
        crate::dialect::Frontend::supports_account_statements(self)
    }

    fn source_span(&self, sql: &str, error: &DbError) -> trixdb_core::Span {
        crate::dialect::Frontend::source_span(self, sql, error)
    }

    fn cached_expression(
        &self,
        catalog: &CatalogState,
        key: DefinitionKey,
        sql: &str,
    ) -> Result<Arc<Expr>, DbError> {
        crate::dialect::Frontend::cached_expression(self, catalog, key, sql)
    }

    fn expression_text(&self, source: &str, name: Option<&str>, expr: &Expr) -> String {
        crate::dialect::Frontend::expression_text(self, source, name, expr)
    }

    fn view_query_text(&self, source: &str, query: &sqlparser::ast::Query) -> String {
        crate::dialect::Frontend::view_query_text(self, source, query)
    }
}
/// Normalize a possibly qualified object name under a session's frontend.
pub fn object_name_parts(
    name: &ObjectName,
    config: &dyn BindConfig,
) -> Result<Vec<String>, trixdb_core::DbError> {
    config.frontend().object_name_parts(name)
}

/// Normalize one parsed identifier to its canonical lookup key.
pub fn normalize_ident(ident: &Ident, dialect: Dialect) -> String {
    Frontend::for_dialect(dialect).normalize_ident(ident)
}

/// Return the final identifier component of an object name.
pub fn object_last_name(
    name: &ObjectName,
    dialect: Dialect,
) -> Result<String, trixdb_core::DbError> {
    let Some(ident) = name.0.last().and_then(|part| part.as_ident()) else {
        return Err(trixdb_core::DbError::Unsupported(
            "function-generated object names are not supported".into(),
        ));
    };
    Ok(normalize_ident(ident, dialect))
}

/// The declared spelling of one identifier exactly as written, quotes stripped.
pub fn raw_spelling(ident: &Ident) -> String {
    ident.value.clone()
}

/// The declared spelling of the final component of an object name.
pub fn raw_object_spelling(name: &ObjectName) -> Option<String> {
    name.0
        .last()
        .and_then(|part| part.as_ident())
        .map(|ident| ident.value.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_core::Dialect;

    fn parse_statement(sql: &str, dialect: Dialect) -> Result<ParsedStatement, DbError> {
        super::parse_statement(sql, dialect)
    }

    #[test]
    fn client_text_cannot_spell_a_grammar_marker() {
        for sql in [
            "SELECT 1 AS \"TRIXDB$ROUTINE\" FROM dual",
            "SELECT x FROM t ORDER BY \"TRIXDB$SIBLINGS\", x",
            "SELECT CAST(x AS TRIX$IDS) FROM t",
            "SELECT JSON_VALUE(d, '$.a', 'TRIX$JSON:x') FROM t",
        ] {
            let error = parse_statement(sql, Dialect::Oracle).unwrap_err();
            assert!(error.to_string().contains("reserved"), "{sql}: {error}");
        }
        parse_statement(
            "SELECT 'TRIXDB$x' AS trixdb_note FROM dual",
            Dialect::Oracle,
        )
        .unwrap();
    }

    /// One lexical case: the statement text and, per bind occurrence in text
    /// order, the written placeholder and the slot it reads.
    fn lexical(sql: &str, dialect: Dialect, binds: &[(&str, u32)]) {
        let parsed = parse_statement(sql, dialect).unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert_eq!(&*parsed.original_sql, sql, "source is kept as written");
        let found: Vec<(&str, u32)> = parsed
            .bind_layout
            .occurrences
            .iter()
            .map(|o| (&sql[o.byte_start..o.byte_end], o.slot))
            .collect();
        assert_eq!(found, binds, "{sql}");
    }

    #[test]
    fn oracle_lexical_fixtures() {
        let o = Dialect::Oracle;
        // Comments hide placeholders and terminators.
        lexical("SELECT :a /* :b ; */ FROM dual -- :c", o, &[(":a", 0)]);
        // Doubled quotes and strings holding quote-like text.
        lexical(
            "SELECT 'it''s :x', 'say \"?\"', :x FROM dual",
            o,
            &[(":x", 0)],
        );
        // q-quotes with every delimiter shape, holding quotes and binds.
        lexical(
            "SELECT q'[a ' :b ;]', q'{''}', q'!x'!', :c FROM dual",
            o,
            &[(":c", 0)],
        );
        // Quoted identifiers are names, not text to scan.
        lexical("SELECT \"a :b\", :d FROM t", o, &[(":d", 0)]);
        // Byte spans after multi-byte characters.
        lexical("SELECT 'é€🚀', :n FROM dual", o, &[(":n", 0)]);
        // Repeated names share a slot; numbers are explicit positions.
        lexical(
            "SELECT :v, :w, :V FROM dual",
            o,
            &[(":v", 0), (":w", 1), (":V", 0)],
        );
        lexical(
            "SELECT :2, :1, :2 FROM dual",
            o,
            &[(":2", 1), (":1", 0), (":2", 1)],
        );
    }

    #[test]
    fn mysql_lexical_fixtures() {
        let m = Dialect::MySql;
        lexical("SELECT ? /* ? */ # ?\n, ? -- ?", m, &[("?", 0), ("?", 1)]);
        lexical("SELECT 'a\\'?b', \"?\", ?", m, &[("?", 0)]);
        lexical("SELECT `a?b`, ? FROM `t`", m, &[("?", 0)]);
        lexical("SELECT 'é€🚀', ?", m, &[("?", 0)]);
    }

    #[test]
    fn parse_statement_preserves_unicode_sql_text() {
        let sql = "select 'café 🚀 ' as txt from dual";
        let parsed = parse_statement(sql, Dialect::Oracle).unwrap();
        assert_eq!(&*parsed.original_sql, sql);
    }

    #[test]
    fn oracle_not_null_enable_parses_as_plain_not_null() {
        let parsed = parse_statement(
            "CREATE TABLE t (id NUMBER NOT NULL ENABLE, name VARCHAR2(30))",
            Dialect::Oracle,
        )
        .unwrap();
        let Statement::CreateTable(create) = &parsed.statement else {
            panic!("expected CREATE TABLE, got {:?}", parsed.statement);
        };
        let id = &create.columns[0];
        assert!(
            id.options
                .iter()
                .any(|o| matches!(o.option, sqlparser::ast::ColumnOption::NotNull))
        );
    }

    #[test]
    fn oracle_enable_validate_suffixes_blank_on_anchored_items() {
        for sql in [
            "CREATE TABLE t (id NUMBER PRIMARY KEY ENABLE)",
            "CREATE TABLE t (id NUMBER, CONSTRAINT pk_t PRIMARY KEY (id) ENABLE VALIDATE)",
            "CREATE TABLE t (id NUMBER UNIQUE ENABLE, c VARCHAR2(5) CHECK (c <> 'x') ENABLE)",
            "CREATE TABLE t (id NUMBER REFERENCES parent (id) ENABLE)",
            "ALTER TABLE t ADD CONSTRAINT ck_u UNIQUE (id) ENABLE",
        ] {
            parse_statement(sql, Dialect::Oracle).unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
    }

    #[test]
    fn oracle_enforcement_changing_states_parse_and_record_hints() {
        for (sql, name, kind, state) in [
            (
                "CREATE TABLE t (id NUMBER PRIMARY KEY DISABLE VALIDATE)",
                None,
                trixdb_dialect_oracle::ddl::OracleConstraintKind::PrimaryKey,
                trixdb_core::ConstraintState::DISABLED,
            ),
            (
                "CREATE TABLE t (id NUMBER, CONSTRAINT ck CHECK (id > 0) NOVALIDATE)",
                Some("CK"),
                trixdb_dialect_oracle::ddl::OracleConstraintKind::Check,
                trixdb_core::ConstraintState::ENABLED_NOT_VALIDATED,
            ),
        ] {
            let parsed =
                parse_statement(sql, Dialect::Oracle).unwrap_or_else(|e| panic!("{sql}: {e}"));
            let hint = parsed
                .create_hints
                .constraint_states
                .iter()
                .find(|h| h.kind == kind && h.name.as_deref() == name)
                .unwrap_or_else(|| panic!("{sql}: missing hint"));
            assert_eq!(hint.state, state, "{sql}");
        }
    }

    #[test]
    fn unnamed_not_null_disable_parses_as_no_constraint() {
        parse_statement(
            "CREATE TABLE t (id NUMBER NOT NULL DISABLE)",
            Dialect::Oracle,
        )
        .unwrap();
        // A named one still carries a state this engine cannot store.
        let err = parse_statement(
            "CREATE TABLE t (id NUMBER CONSTRAINT nn NOT NULL DISABLE)",
            Dialect::Oracle,
        )
        .unwrap_err();
        assert!(err.to_string().contains("DISABLE"), "{err}");
    }

    #[test]
    fn constraint_state_words_in_strings_and_quoted_idents_untouched() {
        // ENABLE inside a string literal or quoted identifier is not a state.
        let sql = "CREATE TABLE t (id NUMBER NOT NULL, note VARCHAR2(20) DEFAULT 'ENABLE')";
        parse_statement(sql, Dialect::Oracle).unwrap();
        let sql = "CREATE TABLE t (\"ENABLE\" NUMBER NOT NULL)";
        parse_statement(sql, Dialect::Oracle).unwrap();
    }

    #[test]
    fn non_constraint_enable_still_fails_as_before() {
        // No constraint anchor in the item: no blanking, original parse error.
        let err =
            parse_statement("CREATE TABLE t (id NUMBER ENABLE)", Dialect::Oracle).unwrap_err();
        assert!(matches!(err, DbError::Syntax(_)), "got {err}");
    }

    #[test]
    fn parses_oracle_explain_plan_for_as_explain() {
        let parsed =
            parse_statement("EXPLAIN PLAN FOR SELECT * FROM dual", Dialect::Oracle).unwrap();
        assert!(matches!(parsed.statement, Statement::Explain { .. }));
    }

    #[test]
    fn parses_oracle_manual_partition_ddl_as_ast() {
        let parsed = parse_statement(
            "ALTER TABLE events DROP PARTITION P_2020_01",
            Dialect::Oracle,
        )
        .unwrap();
        assert!(matches!(parsed.statement, Statement::AlterTable(_)));

        let parsed = parse_statement(
            "ALTER TABLE events TRUNCATE PARTITION P_2020_01 DROP STORAGE",
            Dialect::Oracle,
        )
        .unwrap();
        assert!(matches!(parsed.statement, Statement::Truncate(_)));
    }

    #[test]
    fn source_preservation_and_lexical_bind_order() {
        let sql = "/* leading */ SELECT :2, :1, :2, 'caf\u{e9}', q'[O''Reilly]' FROM dual";
        let parsed = parse_statement(sql, Dialect::Oracle).unwrap();
        assert_eq!(&*parsed.original_sql, &sql["/* leading */ ".len()..]);
        assert_eq!(parsed.bind_layout.arity, 2);
        assert_eq!(parsed.bind_layout.occurrences.len(), 3);
        let slots: Vec<u32> = parsed
            .bind_layout
            .occurrences
            .iter()
            .map(|occurrence| occurrence.slot)
            .collect();
        assert_eq!(slots, vec![1, 0, 1]);

        let mysql = "SELECT `Mixed`, 'it\\'s' FROM t -- trailing";
        let parsed = parse_statement(mysql, Dialect::MySql).unwrap();
        assert_eq!(&*parsed.original_sql, mysql);
    }

    #[test]
    fn oracle_extensions_are_classified_by_their_frontend() {
        let parsed = parse_statement(
            "INSERT ALL INTO a VALUES (:1) INTO b VALUES (seq.NEXTVAL) SELECT 1 FROM dual",
            Dialect::Oracle,
        )
        .unwrap();
        assert!(matches!(
            parsed.extension.as_deref(),
            Some(StatementExtension::InsertAll(_))
        ));
        assert!(parsed.is_dml() && !parsed.is_ddl());
        assert!(parsed.effects().allocates_sequence);
        assert_eq!(parsed.bind_layout.arity, 1);

        let alter =
            parse_statement("ALTER SESSION SET CURRENT_SCHEMA = s", Dialect::Oracle).unwrap();
        assert!(alter.is_session_state());
        assert!(!alter.effects().refused_by_read_only_session());
    }

    #[test]
    fn oracle_only_grammar_is_refused_by_the_mysql_frontend() {
        for sql in [
            "INSERT ALL INTO a VALUES (1) SELECT 1 FROM dual",
            "ALTER SESSION SET CURRENT_SCHEMA = s",
            "COMMENT ON TABLE t IS 'x'",
        ] {
            assert!(parse_statement(sql, Dialect::MySql).is_err(), "{sql}");
        }
    }

    struct FuzzRng(u64);

    impl FuzzRng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn text(&mut self, alphabet: &[char], max: usize) -> String {
            let len = (self.next() as usize) % (max + 1);
            (0..len)
                .map(|_| alphabet[(self.next() as usize) % alphabet.len()])
                .collect()
        }

        fn fragments(&mut self, fragments: &[&str], max_parts: usize) -> String {
            let parts = (self.next() as usize) % (max_parts + 1);
            let mut out = String::new();
            for _ in 0..parts {
                out.push_str(fragments[(self.next() as usize) % fragments.len()]);
                if self.next() & 3 == 0 {
                    out.push(' ');
                }
            }
            out
        }
    }

    fn no_panic<T>(what: &str, input: &[u8], f: impl FnOnce() -> T) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        assert!(
            result.is_ok(),
            "{what} panicked for malformed input {input:02x?}"
        );
    }

    fn no_panic_text<T>(what: &str, input: &str, f: impl FnOnce() -> T) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        assert!(
            result.is_ok(),
            "{what} panicked for malformed input {input:?}"
        );
    }

    #[test]
    fn parser_and_bind_scanner_never_panic_on_fuzzed_sql() {
        let fragments = [
            "SELECT", ":", "?", "$", "1", "x", "(", ")", ",", "'a'", "\"q\"", "/*", "*/", "--",
            "\n", "FROM", "DUAL", "WHERE", "=", "AND", "NOT", "BETWEEN", "NULL", "OR", "||", "q'[",
            "]'", ";", "`", "N'", "x'00'", "CAST", "AS", "INTERVAL", "DATE", "''", "@",
        ];
        let mut rng = FuzzRng(0x243f_6a88_85a3_08d3);
        for _ in 0..2500 {
            let parts = (rng.next() as usize % 24) + 1;
            let mut sql = String::new();
            for _ in 0..parts {
                sql.push_str(fragments[rng.next() as usize % fragments.len()]);
                if rng.next().is_multiple_of(3) {
                    sql.push(' ');
                }
            }
            for dialect in [Dialect::Oracle, Dialect::MySql] {
                no_panic("parse_statement", sql.as_bytes(), || {
                    let _ = parse_statement(&sql, dialect);
                });
            }
        }
    }

    #[test]
    fn lexical_extensions_and_script_scanners_never_panic_on_fuzzed_text() {
        let fragments = [
            "SELECT",
            " ",
            ":",
            ":1",
            ":a",
            "?",
            "'",
            "\"",
            "q'[",
            "]'",
            "/*",
            "*/",
            "--",
            "\n",
            "#",
            "N'",
            "x'",
            "0x",
            "e",
            "E",
            "+",
            "-",
            ".",
            "||",
            ";",
            "/",
            "$",
            "\\",
            "(",
            ")",
            ",",
            "@",
            "BEGIN",
            "END",
            "DECLARE",
            "CREATE",
            "PROCEDURE",
            "\\u{fffd}",
            "??",
            "\\0",
        ];
        let alphabet: Vec<char> = "abcXYZ0123 :?';\"`[]{}()/*-+\\n\\r\\0\\u{fffd}??\\\\$.,#@"
            .chars()
            .collect();
        let mut rng = FuzzRng(0x4528_21e6_38d0_1377);
        for case in 0..3000 {
            let sql = if rng.next() & 1 == 0 {
                rng.fragments(&fragments, 20)
            } else {
                rng.text(&alphabet, 80)
            };
            no_panic_text("skip_leading_comments", &sql, || {
                let _ = trixdb_core::sqltext::skip_leading_comments(&sql);
            });
            no_panic_text("select_item_sources", &sql, || {
                let _ = trixdb_core::sqltext::select_item_sources(&sql);
            });
            no_panic_text("split_statements", &sql, || {
                let _ = trixdb_dialect_oracle::script::split_statements(&sql);
            });
            no_panic_text("is_plsql_block", &sql, || {
                let _ = trixdb_dialect_oracle::script::is_plsql_block(&sql);
            });
            no_panic_text("is_program_unit_ddl", &sql, || {
                let _ = trixdb_dialect_oracle::script::is_program_unit_ddl(&sql);
            });
            for dialect in [Dialect::Oracle, Dialect::MySql] {
                no_panic_text("parse_statement", &sql, || {
                    if let Ok(parsed) = parse_statement(&sql, dialect) {
                        let _ = parsed.is_ddl();
                        let _ = parsed.is_tx_control();
                        let _ = parsed.is_session_state();
                        let _ = parsed.has_returning();
                        let _ = parsed.is_dml();
                        let _ = parsed.effects();
                        for occurrence in &parsed.bind_layout.occurrences {
                            assert!(
                                occurrence.byte_start <= occurrence.byte_end
                                    && occurrence.byte_end <= sql.len(),
                                "case {case}: bind range out of bounds in {sql:?}"
                            );
                            assert!(
                                sql.is_char_boundary(occurrence.byte_start)
                                    && sql.is_char_boundary(occurrence.byte_end),
                                "case {case}: bind range splits UTF-8 in {sql:?}"
                            );
                        }
                    }
                });
                no_panic_text("classify_for_guard", &sql, || {
                    let _ = crate::classify::classify_for_guard(&sql, dialect);
                });
                no_panic_text("enforce_guard_sql", &sql, || {
                    let _ = crate::classify::enforce_guard_sql(&sql, dialect);
                });
            }
        }

        for sql in [
            "SELECT q'[a ' :b ;]' FROM dual",
            "SELECT q'{''}', q'!x'!' FROM dual",
            "SELECT 'it''s :x', :x FROM dual",
            "SELECT /* :hidden */ :shown FROM dual",
            "SELECT \"a :b\", :c FROM dual",
            "SELECT 1e3, .5, 5., -0.0e-3 FROM dual",
            "SELECT DATE '2024-01-01', INTERVAL '1' DAY FROM dual",
        ] {
            let parsed = parse_statement(sql, Dialect::Oracle)
                .unwrap_or_else(|error| panic!("{sql}: {error}"));
            for occurrence in &parsed.bind_layout.occurrences {
                assert!(sql.is_char_boundary(occurrence.byte_start));
                assert!(sql.is_char_boundary(occurrence.byte_end));
            }
        }
        assert!(parse_statement("SELECT FROM", Dialect::Oracle).is_err());
        assert!(parse_statement("SELECT 1 /* unterminated", Dialect::Oracle).is_err());
        assert!(parse_statement("SELECT q'[unterminated", Dialect::Oracle).is_err());
        let _ = parse_statement(
            ";Z[(\\0[\\u{fffd}:\\0c\\u{1f600}/\\u{fffd}\\n]",
            Dialect::Oracle,
        );
    }
}

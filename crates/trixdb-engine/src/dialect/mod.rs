//! Dialect semantics and closed frontend dispatch (G14, T13).
//!
//! Both Oracle and MySQL frontends now live in their own crates:
//! `trixdb-dialect-oracle` and `trixdb-dialect-mysql`.

pub use trixdb_dialect_mysql as mysql;
pub use trixdb_dialect_oracle as oracle;
pub use trixdb_ir::dialect::{
    DialectSemantics, ParamSlot, SEMANTICS_VERSION,
};

use std::borrow::Cow;

use sqlparser::ast::{BinaryOperator, Expr, Ident, ObjectName, Query, TableFactor};
use trixdb_core::Dialect;
use trixdb_frontend_support::script::ProceduralEntry;
use trixdb_frontend_support::ddl::{ColumnChange, ColumnSpec, ConstraintSpec};
use trixdb_frontend_support::lower::{LowerHost, RelationShapes};
use trixdb_ir::Scope;
use trixdb_ir::expr::{AggregateSpec, BoundExpr, BuiltinDef};

/// The session/config values the shared expression binder reads. Keeping the
/// binder behind this port lets frontend-support depend on the language
/// vocabulary without importing engine session state.
pub trait BindConfig {
    fn frontend(&self) -> Frontend;
    fn dialect(&self) -> Dialect;
    fn semantics(&self) -> DialectSemantics;
    fn offset_at(&self, utc_micros: i64) -> i16;
    fn time_zone_minutes(&self) -> i16;
    fn time_zone_region(&self) -> Option<&str>;
    fn last_insert_id(&self) -> u64;
    fn row_count(&self) -> i64;
    fn user(&self) -> &str;
    fn user_id(&self) -> u64;
    fn schema(&self) -> &str;
    fn empty_string_as_null(&self) -> bool;
    fn system_variable(&self, name: &str) -> Result<trixdb_core::Value, trixdb_core::DbError>;
    fn user_variable(&self, name: &str) -> trixdb_core::Value;
    fn date_format(&self) -> Option<&str>;
    fn timestamp_format(&self) -> Option<&str>;
    fn capture_creation(&self) -> trixdb_catalog::CreationContext;
}

impl BindConfig for trixdb_catalog::CreationContext {
    fn frontend(&self) -> Frontend {
        Frontend::for_dialect(self.dialect)
    }

    fn dialect(&self) -> Dialect {
        self.dialect
    }

    fn semantics(&self) -> DialectSemantics {
        Frontend::for_dialect(self.dialect).semantics()
    }

    fn offset_at(&self, utc_micros: i64) -> i16 {
        self.settings
            .time_zone_region
            .as_deref()
            .and_then(|region| trixdb_ir::zone::region_offset_minutes(region, utc_micros))
            .unwrap_or(self.settings.time_zone_minutes)
    }

    fn time_zone_minutes(&self) -> i16 {
        self.settings.time_zone_minutes
    }

    fn time_zone_region(&self) -> Option<&str> {
        self.settings.time_zone_region.as_deref()
    }

    fn last_insert_id(&self) -> u64 {
        0
    }

    fn row_count(&self) -> i64 {
        -1
    }

    fn user(&self) -> &str {
        &self.schema
    }

    fn user_id(&self) -> u64 {
        0
    }

    fn schema(&self) -> &str {
        &self.schema
    }

    fn empty_string_as_null(&self) -> bool {
        self.empty_string_as_null
    }

    fn system_variable(&self, name: &str) -> Result<trixdb_core::Value, trixdb_core::DbError> {
        let assigned = std::collections::BTreeMap::new();
        trixdb_dialect_mysql::variables::system_variable(
            &trixdb_dialect_mysql::variables::SessionValues {
                assigned: &assigned,
                autocommit: false,
                last_insert_id: 0,
            },
            name,
        )
    }

    fn user_variable(&self, _name: &str) -> trixdb_core::Value {
        trixdb_core::Value::Null
    }

    fn date_format(&self) -> Option<&str> {
        self.settings.date_format.as_deref()
    }

    fn timestamp_format(&self) -> Option<&str> {
        self.settings.timestamp_format.as_deref()
    }

    fn capture_creation(&self) -> trixdb_catalog::CreationContext {
        self.clone()
    }
}

/// Closed dispatch over the supported SQL frontends (G14.B).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frontend {
    Oracle(trixdb_dialect_oracle::OracleProfile),
    MySql(trixdb_dialect_mysql::MysqlProfile),
}

impl Frontend {
    pub fn for_dialect(dialect: Dialect) -> Self {
        match dialect {
            Dialect::Oracle => Self::Oracle(trixdb_dialect_oracle::OracleProfile::default()),
            Dialect::MySql => Self::MySql(trixdb_dialect_mysql::MysqlProfile::default()),
        }
    }

    /// The `sqlparser` grammar and tokenizer of this frontend.
    pub fn grammar(&self) -> &'static dyn sqlparser::dialect::Dialect {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::grammar_dialect(),
            Self::MySql(_) => trixdb_dialect_mysql::grammar_dialect(),
        }
    }

    pub fn semantics(&self) -> DialectSemantics {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::SEMANTICS,
            Self::MySql(_) => trixdb_dialect_mysql::SEMANTICS,
        }
    }

    pub fn diagnose(&self, fault: &trixdb_core::Fault) -> trixdb_core::Diagnostic {
        match self {
            Self::Oracle(p) => trixdb_dialect_oracle::render(fault, p),
            Self::MySql(p) => trixdb_dialect_mysql::render(fault, p),
        }
    }

    /// Frontend-owned identifier resolution key (G14.B).
    pub fn normalize_ident(&self, ident: &Ident) -> String {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::naming::normalize_ident(ident),
            Self::MySql(_) => trixdb_dialect_mysql::naming::normalize_ident(ident),
        }
    }

    /// Frontend-owned folding of an already textual unquoted name.
    pub fn fold_unquoted(&self, name: &str) -> String {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::naming::fold_unquoted(name),
            Self::MySql(_) => trixdb_dialect_mysql::naming::fold_unquoted(name),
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
            Self::MySql(_) => trixdb_dialect_mysql::statement::parse_select_query(sql),
        }
    }

    /// Parse one scalar SQL expression with trailing-clause rejection.
    pub fn parse_scalar_expression(&self, sql: &str) -> Result<Expr, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::statement::parse_scalar_expression(sql),
            Self::MySql(_) => trixdb_dialect_mysql::statement::parse_scalar_expression(sql),
        }
    }

    /// Resolve an upper-cased builtin function name of this frontend.
    pub fn builtin(&self, name: &str) -> Option<BuiltinDef> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::lookup(name),
            Self::MySql(_) => trixdb_dialect_mysql::functions::lookup(name),
        }
    }

    /// Whether `name`, read without parentheses, is a statement or session
    /// value.
    pub fn is_system_value(&self, name: &str) -> bool {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::is_system_value(name),
            Self::MySql(_) => trixdb_dialect_mysql::functions::is_system_value(name),
        }
    }

    /// An unquoted name this frontend reads as a variable or a session value;
    /// `name` is its folded spelling.
    pub fn lower_identifier<H: LowerHost>(
        &self,
        host: &mut H,
        name: &str,
        scope: &Scope,
    ) -> Result<Option<BoundExpr>, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => Ok(trixdb_dialect_oracle::lower::identifier(host, name, scope)),
            Self::MySql(_) => trixdb_dialect_mysql::lower::identifier(host, name),
        }
    }

    /// The forms of `expr` this frontend lowers itself; `None` leaves it to
    /// the shared binder.
    pub fn lower_expression<H: LowerHost>(
        &self,
        host: &mut H,
        expr: &Expr,
        scope: &Scope,
    ) -> Result<Option<BoundExpr>, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::lower::expression(host, expr, scope),
            Self::MySql(_) => trixdb_dialect_mysql::lower::expression(host, expr, scope),
        }
    }

    /// An aggregate over an ordering, for a name
    /// [`Frontend::is_ordered_aggregate`] accepts.
    pub fn lower_ordered_aggregate<H: LowerHost>(
        &self,
        host: &mut H,
        function: &sqlparser::ast::Function,
        name: &str,
        scope: &Scope,
    ) -> Result<AggregateSpec, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => {
                trixdb_dialect_oracle::lower::ordered_aggregate(host, function, name, scope)
            }
            Self::MySql(_) => {
                trixdb_dialect_mysql::lower::ordered_aggregate(host, function, name, scope)
            }
        }
    }

    /// The arguments this frontend supplies for the ones a builtin call omits.
    pub fn default_arguments<H: LowerHost>(
        &self,
        host: &H,
        name: &str,
        args: &mut Vec<BoundExpr>,
    ) {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::lower::default_arguments(host, name, args),
            Self::MySql(_) => {}
        }
    }

    /// The rewrites this frontend applies to a query before binding.
    pub fn lower_query<'a, S: RelationShapes>(
        &self,
        query: &'a Query,
        shapes: &S,
    ) -> Result<Cow<'a, Query>, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => {
                match trixdb_dialect_oracle::outer_join::lower_query(query, shapes)? {
                    Cow::Borrowed(query) => trixdb_dialect_oracle::rowid::lower_query(query, shapes),
                    Cow::Owned(joined) => Ok(Cow::Owned(
                        trixdb_dialect_oracle::rowid::lower_query(&joined, shapes)?.into_owned(),
                    )),
                }
            }
            Self::MySql(_) => Ok(Cow::Borrowed(query)),
        }
    }

    /// The derived table a table factor lowers to in this frontend.
    pub fn lower_table_factor<S: RelationShapes>(
        &self,
        factor: &TableFactor,
        shapes: &S,
    ) -> Result<Option<TableFactor>, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::pivot::lower(factor, shapes),
            Self::MySql(_) => Ok(None),
        }
    }

    /// What a column definition declares under this frontend.
    pub fn lower_column(
        &self,
        column: &sqlparser::ast::ColumnDef,
        hints: Option<&trixdb_dialect_oracle::ddl::OracleCreateHints>,
    ) -> Result<ColumnSpec, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::table::column(column, hints),
            Self::MySql(_) => trixdb_dialect_mysql::table::column(column),
        }
    }

    /// What a table constraint declares under this frontend.
    pub fn lower_constraint(
        &self,
        constraint: &sqlparser::ast::TableConstraint,
    ) -> Result<ConstraintSpec, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::table::constraint(constraint),
            Self::MySql(_) => trixdb_dialect_mysql::table::constraint(constraint),
        }
    }

    /// What a change to an existing column declares under this frontend.
    pub fn lower_change<'a>(
        &self,
        column: &Ident,
        data_type: Option<&sqlparser::ast::DataType>,
        options: impl IntoIterator<Item = &'a sqlparser::ast::ColumnOption>,
        default_on_null: bool,
    ) -> Result<ColumnChange, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::table::change(
                column,
                data_type,
                options,
                default_on_null,
            ),
            Self::MySql(_) => trixdb_dialect_mysql::table::change(
                column,
                data_type,
                options,
                default_on_null,
            ),
        }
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
            Self::MySql(_) => Err((left, right)),
        }
    }

    /// Whether `name` is an aggregate over an ordering.
    pub fn is_ordered_aggregate(&self, name: &str) -> bool {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::is_ordered_aggregate(name),
            Self::MySql(_) => trixdb_dialect_mysql::functions::is_ordered_aggregate(name),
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
            Self::MySql(_) => trixdb_dialect_mysql::naming::fold_unquoted(text),
        }
    }

    /// Whether a call of `name` may not repeat its result.
    pub fn is_nondeterministic_call(&self, name: &str) -> bool {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::is_nondeterministic_call(name),
            Self::MySql(_) => trixdb_dialect_mysql::functions::is_nondeterministic_call(name),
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
            Self::MySql(_) => trixdb_dialect_mysql::dictionary::relation(parts),
        }
    }

    /// The canonical type a declared column or cast type means.
    pub fn data_type(
        &self,
        ast: &sqlparser::ast::DataType,
    ) -> Result<trixdb_core::DataType, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::types::convert_data_type(ast),
            Self::MySql(_) => trixdb_dialect_mysql::types::convert_data_type(ast),
        }
    }

    /// The statements of a script, split by this frontend's lexical rules.
    pub fn split_statements(&self, sql: &str) -> Result<Vec<String>, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::script::split_statements(sql),
            Self::MySql(_) => trixdb_dialect_mysql::script::split_statements(sql),
        }
    }

    /// How `sql` enters the procedural language, if it does.
    pub fn procedural_entry<'a>(&self, sql: &'a str) -> Option<ProceduralEntry<'a>> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::script::procedural_entry(sql),
            Self::MySql(_) => trixdb_dialect_mysql::script::procedural_entry(sql),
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
        trixdb_frontend_support::stored_text::view_query(
            source,
            query,
            self.grammar(),
            &|text| self.parse_select_query(text),
        )
    }
}

/// Byte span of a missing object name in stored SQL under `dialect`.
pub fn source_span(
    sql: &str,
    dialect: Dialect,
    error: &trixdb_core::DbError,
) -> trixdb_core::Span {
    Frontend::for_dialect(dialect).source_span(sql, error)
}

/// Normalize a possibly qualified object name under a session's frontend.
pub fn object_name_parts(
    name: &ObjectName,
    config: &dyn BindConfig,
) -> Result<Vec<String>, trixdb_core::DbError> {
    config.frontend().object_name_parts(name)
}

/// Normalize an object name under an explicit dialect.
pub fn object_name_parts_for_dialect(
    name: &ObjectName,
    dialect: Dialect,
) -> Result<Vec<String>, trixdb_core::DbError> {
    Frontend::for_dialect(dialect).object_name_parts(name)
}

/// Split normalized name parts into `(schema, object)`.
pub fn resolve_schema_name(parts: &[String], config: &dyn BindConfig) -> (String, String) {
    config.frontend().resolve_schema_name(parts, config.schema())
}

/// Normalize one parsed identifier to its canonical lookup key.
pub fn normalize_ident(ident: &Ident, dialect: Dialect) -> String {
    Frontend::for_dialect(dialect).normalize_ident(ident)
}

/// Normalize an already available identifier string to its canonical lookup key.
pub fn fold_unquoted(name: &str, dialect: Dialect) -> String {
    Frontend::for_dialect(dialect).fold_unquoted(name)
}

/// Convert a possibly qualified object name to `(schema, object)`.
pub fn object_schema_name(
    name: &ObjectName,
    default_schema: &str,
    dialect: Dialect,
) -> Result<(String, String), trixdb_core::DbError> {
    let mut parts = Vec::new();
    for part in &name.0 {
        let Some(ident) = part.as_ident() else {
            return Err(trixdb_core::DbError::Unsupported(
                "function-generated object names are not supported".into(),
            ));
        };
        parts.push(normalize_ident(ident, dialect));
    }
    match parts.as_slice() {
        [object] => Ok((default_schema.to_string(), object.clone())),
        [schema, object] => Ok((schema.clone(), object.clone())),
        _ => Err(trixdb_core::DbError::Unsupported(format!(
            "object name `{name}` has too many qualification parts"
        ))),
    }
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

/// Normalize a qualified sequence reference such as `seq` or `s.seq`.
pub fn compound_object_name(
    parts: &[Ident],
    default_schema: &str,
    dialect: Dialect,
) -> Result<(String, String), trixdb_core::DbError> {
    let normalized = parts
        .iter()
        .map(|part| normalize_ident(part, dialect))
        .collect::<Vec<_>>();
    match normalized.as_slice() {
        [object] => Ok((default_schema.to_string(), object.clone())),
        [schema, object] => Ok((schema.clone(), object.clone())),
        _ => Err(trixdb_core::DbError::Unsupported(
            "too many qualification parts in object reference".into(),
        )),
    }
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

/// Convenience helper retaining closed semantics dispatch for callers.
pub fn semantics_for(dialect: Dialect) -> DialectSemantics {
    Frontend::for_dialect(dialect).semantics()
}

#[cfg(test)]
mod stored_text_tests {
    use super::*;

    fn written(source: &str, name: Option<&str>, expr_sql: &str) -> String {
        let frontend = Frontend::for_dialect(Dialect::Oracle);
        let expr = frontend.parse_scalar_expression(expr_sql).unwrap();
        frontend.expression_text(source, name, &expr)
    }

    #[test]
    fn defaults_and_checks_keep_the_written_text() {
        let sql = "CREATE TABLE t (a NUMBER DEFAULT 1  +  /* one */ 2 NOT NULL, \
                   b NUMBER DEFAULT 1+2, CONSTRAINT c CHECK (a>0   AND b>0))";
        assert_eq!(
            written(sql, Some("A"), "1 + 2"),
            "1  +  /* one */ 2"
        );
        assert_eq!(written(sql, Some("B"), "1 + 2"), "1+2");
        assert_eq!(
            written(sql, Some("C"), "a > 0 AND b > 0"),
            "a>0   AND b>0"
        );
    }

    #[test]
    fn view_text_is_the_written_query() {
        let parsed = crate::parser::parse_statement(
            "CREATE VIEW v (x) AS select   '\u{fffd}',  q'[;]' /* kept */ from dual",
            Dialect::Oracle,
        )
        .unwrap();
        let sqlparser::ast::Statement::CreateView(view) = &parsed.statement else {
            panic!("expected a view");
        };
        let frontend = Frontend::for_dialect(Dialect::Oracle);
        assert_eq!(
            frontend.view_query_text(&parsed.original_sql, &view.query),
            "select   '\u{fffd}',  q'[;]' /* kept */ from dual"
        );
    }

    #[test]
    fn a_definition_absent_from_the_text_is_formatted() {
        assert_eq!(written("ALTER TABLE t ADD a NUMBER", None, "7"), "7");
    }
}

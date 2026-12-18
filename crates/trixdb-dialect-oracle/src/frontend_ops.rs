//! Parser-aware frontend operations implemented by the Oracle frontend crate.

use std::borrow::Cow;

use sqlparser::ast::{
    BinaryOperator, ColumnDef, ColumnOption, DataType as AstDataType, Expr, Function, Ident,
    ObjectName, Query, TableConstraint, TableFactor,
};
use trixdb_catalog::{CatalogState, DefinitionKey, VirtualRelation};
use trixdb_core::{DataType, DbError};
use trixdb_frontend_support::ddl::{ColumnChange, ColumnSpec, ConstraintSpec, OracleCreateHints};
use trixdb_frontend_support::expr_bind::FrontendOps;
use trixdb_frontend_support::lower::{LowerHost, RelationShapes};
use trixdb_frontend_support::script::ProceduralEntry;
use trixdb_ir::Scope;
use trixdb_ir::dialect::DialectSemantics;
use trixdb_ir::expr::{AggregateSpec, BoundExpr, BuiltinDef};

use crate::diagnostic::OracleProfile;

impl FrontendOps for OracleProfile {
    fn grammar(&self) -> &'static dyn sqlparser::dialect::Dialect {
        crate::grammar_dialect()
    }

    fn semantics(&self) -> DialectSemantics {
        crate::SEMANTICS
    }

    fn diagnose(&self, fault: &trixdb_core::Fault) -> trixdb_core::Diagnostic {
        crate::render(fault, self)
    }

    fn normalize_ident(&self, ident: &Ident) -> String {
        crate::naming::normalize_ident(ident)
    }

    fn fold_unquoted(&self, name: &str) -> String {
        crate::naming::fold_unquoted(name)
    }

    fn object_name_parts(&self, name: &ObjectName) -> Result<Vec<String>, DbError> {
        let mut out = Vec::new();
        for part in &name.0 {
            let Some(ident) = part.as_ident() else {
                return Err(DbError::Unsupported(
                    "dynamic object name parts are not supported".into(),
                ));
            };
            out.push(self.normalize_ident(ident));
        }
        Ok(out)
    }

    fn resolve_schema_name(&self, parts: &[String], default_schema: &str) -> (String, String) {
        match parts {
            [name] => (default_schema.to_string(), name.clone()),
            [schema, name] => (schema.clone(), name.clone()),
            _ => (
                default_schema.to_string(),
                parts.last().cloned().unwrap_or_default(),
            ),
        }
    }

    fn parse_select_query(&self, sql: &str) -> Result<Query, DbError> {
        crate::statement::parse_select_query(sql)
    }

    fn parse_scalar_expression(&self, sql: &str) -> Result<Expr, DbError> {
        crate::statement::parse_scalar_expression(sql)
    }

    fn builtin(&self, name: &str) -> Option<BuiltinDef> {
        crate::functions::lookup(name)
    }

    fn is_system_value(&self, name: &str) -> bool {
        crate::functions::is_system_value(name)
    }

    fn lower_identifier(
        &self,
        host: &mut dyn LowerHost,
        name: &str,
        scope: &Scope,
    ) -> Result<Option<BoundExpr>, DbError> {
        Ok(crate::lower::identifier(host, name, scope))
    }

    fn lower_expression(
        &self,
        host: &mut dyn LowerHost,
        expr: &Expr,
        scope: &Scope,
    ) -> Result<Option<BoundExpr>, DbError> {
        crate::lower::expression(host, expr, scope)
    }

    fn lower_ordered_aggregate(
        &self,
        host: &mut dyn LowerHost,
        function: &Function,
        name: &str,
        scope: &Scope,
    ) -> Result<AggregateSpec, DbError> {
        crate::lower::ordered_aggregate(host, function, name, scope)
    }

    fn complete(&self, host: &dyn LowerHost, expr: BoundExpr) -> Result<BoundExpr, DbError> {
        crate::typing::complete(host, expr)
    }

    fn result_type(&self, expr: &BoundExpr, release: trixdb_core::Release) -> DataType {
        crate::typing::result_type(expr, release)
    }

    fn bind_value(&self, value: trixdb_core::Value, declared: Option<&DataType>) -> BoundExpr {
        if matches!(value, trixdb_core::Value::Varchar(_)) {
            let ty = declared
                .cloned()
                .unwrap_or(DataType::Varchar { max_len: None });
            return BoundExpr::cast(BoundExpr::literal(value), ty);
        }
        trixdb_ir::expr::typed_bind(value, declared)
    }

    fn lower_query<'a>(
        &self,
        query: &'a Query,
        shapes: &dyn RelationShapes,
    ) -> Result<Cow<'a, Query>, DbError> {
        match crate::outer_join::lower_query(query, shapes)? {
            Cow::Borrowed(query) => crate::rowid::lower_query(query, shapes),
            Cow::Owned(joined) => Ok(Cow::Owned(
                crate::rowid::lower_query(&joined, shapes)?.into_owned(),
            )),
        }
    }

    fn lower_table_factor(
        &self,
        factor: &TableFactor,
        shapes: &dyn RelationShapes,
    ) -> Result<Option<TableFactor>, DbError> {
        crate::pivot::lower(factor, shapes)
    }

    fn lower_column(
        &self,
        column: &ColumnDef,
        hints: Option<&OracleCreateHints>,
    ) -> Result<ColumnSpec, DbError> {
        crate::table::column(column, hints)
    }

    fn lower_constraint(&self, constraint: &TableConstraint) -> Result<ConstraintSpec, DbError> {
        crate::table::constraint(constraint)
    }

    fn lower_change(
        &self,
        column: &Ident,
        data_type: Option<&AstDataType>,
        options: &[&ColumnOption],
        default_on_null: bool,
    ) -> Result<ColumnChange, DbError> {
        crate::table::change(column, data_type, options.iter().copied(), default_on_null)
    }

    fn temporal_arithmetic(
        &self,
        written: (&Expr, &Expr),
        op: &BinaryOperator,
        left: BoundExpr,
        right: BoundExpr,
    ) -> Result<BoundExpr, (BoundExpr, BoundExpr)> {
        crate::lower::temporal_arithmetic(written, op, left, right)
    }

    fn is_ordered_aggregate(&self, name: &str) -> bool {
        crate::functions::is_ordered_aggregate(name)
    }

    fn expression_heading(
        &self,
        text: &str,
        layout: &trixdb_frontend_support::bind::BindLayout,
    ) -> String {
        crate::headings::heading(text, layout)
    }

    fn is_nondeterministic_call(&self, name: &str) -> bool {
        crate::functions::is_nondeterministic_call(name)
    }

    fn virtual_relation(&self, parts: &[String]) -> Option<Box<dyn VirtualRelation>> {
        crate::dictionary::relation(parts)
    }

    fn data_type(&self, ast: &AstDataType) -> Result<DataType, DbError> {
        crate::types::convert_data_type(ast)
    }

    fn split_statements(&self, sql: &str) -> Result<Vec<String>, DbError> {
        crate::script::split_statements(sql)
    }

    fn procedural_entry<'a>(&self, sql: &'a str) -> Option<ProceduralEntry<'a>> {
        crate::script::procedural_entry(sql)
    }

    fn supports_account_statements(&self) -> bool {
        true
    }

    fn source_span(&self, sql: &str, error: &DbError) -> trixdb_core::Span {
        trixdb_frontend_support::origin::source_span(sql, self.grammar(), error)
    }

    fn cached_expression(
        &self,
        catalog: &CatalogState,
        key: DefinitionKey,
        sql: &str,
    ) -> Result<std::sync::Arc<Expr>, DbError> {
        catalog
            .definitions()
            .get_or_try_init(key, || self.parse_scalar_expression(sql))
    }

    fn expression_text(&self, source: &str, name: Option<&str>, expr: &Expr) -> String {
        trixdb_frontend_support::stored_text::expression(
            source,
            name,
            expr,
            self.grammar(),
            &|text| self.parse_scalar_expression(text),
        )
    }

    fn view_query_text(&self, source: &str, query: &Query) -> String {
        trixdb_frontend_support::stored_text::view_query(source, query, self.grammar(), &|text| {
            self.parse_select_query(text)
        })
    }
}

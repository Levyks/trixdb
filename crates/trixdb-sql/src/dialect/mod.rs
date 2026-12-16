//! Dialect semantics and closed frontend dispatch (G14, T13).
//!
//! Both Oracle and MySQL frontends now live in their own crates:
//! `trixdb-dialect-oracle` and `trixdb-dialect-mysql`.

pub use trixdb_dialect_mysql as mysql;
pub use trixdb_dialect_oracle as oracle;
pub use trixdb_ir::dialect::{
    ConcatMode, DialectSemantics, ParamSlot, SEMANTICS_VERSION, UniqueNulls,
};

use sqlparser::ast::{BinaryOperator, Expr, Ident};
use trixdb_core::Dialect;
use trixdb_frontend_support::script::ProceduralEntry;
use trixdb_ir::dialect::{SpecialCall, SystemValue};
use trixdb_ir::expr::{BuiltinDef, JsonFunc};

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
            Self::Oracle(_) => &sqlparser::dialect::OracleDialect {},
            Self::MySql(_) => &sqlparser::dialect::MySqlDialect {},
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

    /// The statement or session value the unquoted upper-case `name` reads.
    pub fn system_value(&self, name: &str) -> Option<SystemValue> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::system_value(name),
            Self::MySql(_) => trixdb_dialect_mysql::functions::system_value(name),
        }
    }

    /// How a call is bound outside the builtin table.
    pub fn special_call(&self, qualifier: Option<&str>, name: &str) -> Option<SpecialCall> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::special_call(qualifier, name),
            Self::MySql(_) => trixdb_dialect_mysql::functions::special_call(qualifier, name),
        }
    }

    /// The JSON function `name` with its argument count range.
    pub fn json_function(&self, name: &str) -> Option<(JsonFunc, usize, usize)> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::json_function(name),
            Self::MySql(_) => trixdb_dialect_mysql::functions::json_function(name),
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

    /// The clauses of a JSON call this frontend's grammar marked, if `text`
    /// is such a marker.
    pub fn json_clauses(
        &self,
        text: &str,
    ) -> Option<Result<trixdb_dialect_oracle::json_clause::LoweredClauses, trixdb_core::DbError>> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::json_clause::lower(text),
            Self::MySql(_) => None,
        }
    }

    /// An operator of this frontend spelled with the engine's own operators.
    pub fn lower_operator(
        &self,
        left: &Expr,
        op: &BinaryOperator,
        right: &Expr,
    ) -> Option<Result<Expr, trixdb_core::DbError>> {
        match self {
            Self::Oracle(_) => None,
            Self::MySql(_) => trixdb_dialect_mysql::grammar::lower_operator(left, op, right),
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
}

/// Convenience helper retaining closed semantics dispatch for callers.
pub fn semantics_for(dialect: Dialect) -> DialectSemantics {
    Frontend::for_dialect(dialect).semantics()
}

//! Oracle column and constraint lowering.

use sqlparser::ast::{ColumnDef, DataType as AstDataType, Ident, TableConstraint};
use sqlparser::tokenizer::Token;
use trixdb_core::{DataType, DbError};
use trixdb_frontend_support::ddl::{
    ColumnSpec, ConstraintSpec, DdlRules, lower_column, lower_constraint,
};

use crate::ddl::OracleCreateHints;

/// The rules of one statement, with the clauses the parser has no place for.
pub struct Rules<'a> {
    hints: Option<&'a OracleCreateHints>,
}

impl DdlRules for Rules<'_> {
    fn name(&self, ident: &Ident) -> String {
        crate::naming::normalize_ident(ident)
    }

    fn data_type(&self, ast: &AstDataType) -> Result<DataType, DbError> {
        crate::types::convert_data_type(ast)
    }

    fn declared_type(&self, _ast: &AstDataType) -> Option<String> {
        None
    }

    fn is_auto_increment(&self, _tokens: &[Token]) -> bool {
        false
    }

    fn default_on_null(&self, column: &str) -> bool {
        self.hints
            .is_some_and(|h| h.default_on_null_columns.iter().any(|c| c == column))
    }

    fn identity_on_null(&self, column: &str) -> bool {
        self.hints
            .is_some_and(|h| h.identity_on_null_columns.iter().any(|c| c == column))
    }
}

pub fn column(
    column: &ColumnDef,
    hints: Option<&OracleCreateHints>,
) -> Result<ColumnSpec, DbError> {
    lower_column(&Rules { hints }, column)
}

pub fn constraint(constraint: &TableConstraint) -> Result<ConstraintSpec, DbError> {
    lower_constraint(&Rules { hints: None }, constraint)
}

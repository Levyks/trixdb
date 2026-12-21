//! Oracle column and constraint lowering.

use sqlparser::ast::{ColumnDef, ColumnOption, DataType as AstDataType, Ident, TableConstraint};
use sqlparser::tokenizer::Token;
use trixdb_core::{DataType, DbError};
use crate::frontend::ddl::{
    ColumnChange, ColumnSpec, ConstraintSpec, DdlRules, lower_change, lower_column,
    lower_constraint,
};

use crate::dialect::oracle::ddl::OracleCreateHints;

/// The rules of one statement, with the clauses the parser has no place for.
pub struct Rules<'a> {
    hints: Option<&'a OracleCreateHints>,
}

impl DdlRules for Rules<'_> {
    fn name(&self, ident: &Ident) -> String {
        crate::dialect::oracle::naming::normalize_ident(ident)
    }

    fn data_type(&self, ast: &AstDataType) -> Result<DataType, DbError> {
        crate::dialect::oracle::types::convert_data_type(ast)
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

    fn supports_deferrable(&self) -> bool {
        true
    }
}

pub fn column(
    column: &ColumnDef,
    hints: Option<&OracleCreateHints>,
) -> Result<ColumnSpec, DbError> {
    lower_column(&Rules { hints }, column)
}

pub fn change<'a>(
    column: &Ident,
    data_type: Option<&AstDataType>,
    options: impl IntoIterator<Item = &'a ColumnOption>,
    default_on_null: bool,
) -> Result<ColumnChange, DbError> {
    lower_change(
        &Rules { hints: None },
        column,
        data_type,
        options,
        default_on_null,
    )
}

pub fn constraint(constraint: &TableConstraint) -> Result<ConstraintSpec, DbError> {
    lower_constraint(&Rules { hints: None }, constraint)
}

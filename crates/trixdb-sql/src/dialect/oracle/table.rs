//! Oracle column and constraint lowering.

use trixdb_core::{DataType, DbError};
use trixdb_syntax::ast::{ColumnDef, DataType as AstDataType, Ident, TableConstraint};

use crate::frontend::ddl::{
    ColumnChange, ColumnSpec, ConstraintSpec, DdlRules, lower_change, lower_column,
    lower_constraint,
};

struct Rules;

impl DdlRules for Rules {
    fn name(&self, ident: &Ident) -> String {
        crate::dialect::oracle::naming::normalize_ident(ident)
    }

    fn data_type(&self, ast: &AstDataType) -> Result<DataType, DbError> {
        crate::dialect::oracle::types::convert_data_type(ast)
    }

    fn declared_type(&self, _ast: &AstDataType) -> Option<String> {
        None
    }

    fn supports_deferrable(&self) -> bool {
        true
    }
}

pub fn column(column: &ColumnDef) -> Result<ColumnSpec, DbError> {
    lower_column(&Rules, column)
}

pub fn change(column: &ColumnDef) -> Result<ColumnChange, DbError> {
    lower_change(&Rules, column)
}

pub fn constraint(constraint: &TableConstraint) -> Result<ConstraintSpec, DbError> {
    lower_constraint(&Rules, constraint)
}

//! MySQL column and constraint lowering: declared types are kept and
//! `AUTO_INCREMENT` makes an identity column.

use sqlparser::ast::{ColumnDef, ColumnOption, DataType as AstDataType, Ident, TableConstraint};
use sqlparser::tokenizer::Token;
use trixdb_core::{DataType, DbError};
use trixdb_frontend_support::ddl::{
    ColumnChange, ColumnSpec, ConstraintSpec, DdlRules, lower_change, lower_column,
    lower_constraint,
};

pub struct Rules;

impl DdlRules for Rules {
    fn name(&self, ident: &Ident) -> String {
        crate::naming::normalize_ident(ident)
    }

    fn data_type(&self, ast: &AstDataType) -> Result<DataType, DbError> {
        crate::types::convert_data_type(ast)
    }

    fn declared_type(&self, ast: &AstDataType) -> Option<String> {
        Some(crate::mysql_type::declared_type(ast).unwrap_or_default())
    }

    fn is_auto_increment(&self, tokens: &[Token]) -> bool {
        tokens
            .iter()
            .any(|t| t.to_string().eq_ignore_ascii_case("AUTO_INCREMENT"))
    }

    fn default_on_null(&self, _column: &str) -> bool {
        false
    }

    fn identity_on_null(&self, _column: &str) -> bool {
        false
    }
}

pub fn column(column: &ColumnDef) -> Result<ColumnSpec, DbError> {
    lower_column(&Rules, column)
}

pub fn change<'a>(
    column: &Ident,
    data_type: Option<&AstDataType>,
    options: impl IntoIterator<Item = &'a ColumnOption>,
    default_on_null: bool,
) -> Result<ColumnChange, DbError> {
    lower_change(&Rules, column, data_type, options, default_on_null)
}

pub fn constraint(constraint: &TableConstraint) -> Result<ConstraintSpec, DbError> {
    lower_constraint(&Rules, constraint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_frontend_support::ddl::IdentityKind;

    #[test]
    fn auto_increment_and_declared_type_are_mysql_rules() {
        let statement = sqlparser::parser::Parser::parse_sql(
            &sqlparser::dialect::MySqlDialect {},
            "CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY)",
        )
        .unwrap()
        .remove(0);
        let sqlparser::ast::Statement::CreateTable(create) = statement else {
            panic!("expected CREATE TABLE");
        };
        let spec = column(&create.columns[0]).unwrap();
        assert_eq!(spec.declared_type.as_deref(), Some("int"));
        assert_eq!(
            spec.identity.map(|i| i.kind),
            Some(IdentityKind::AutoIncrement)
        );
        assert!(matches!(
            spec.constraints.as_slice(),
            [trixdb_frontend_support::ddl::ConstraintSpec::PrimaryKey { .. }]
        ));
    }
}

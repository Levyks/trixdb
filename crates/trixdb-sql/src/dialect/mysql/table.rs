//! MySQL column and constraint lowering: declared types are kept and
//! `AUTO_INCREMENT` makes an identity column.

use crate::frontend::ddl::{
    ColumnChange, ColumnSpec, ConstraintSpec, DdlRules, lower_change, lower_column,
    lower_constraint,
};
use trixdb_catalog::Label;
use trixdb_core::{CollationId, DataType, DbError};
use trixdb_syntax::ast::{
    ColumnDef, ColumnOption, ColumnOptionDef, ConstraintAttributes, DataType as AstDataType, Expr,
    Ident, Statement, TableConstraint,
};

use crate::dialect::mysql::expression::{charset_named, collation_named};

pub struct Rules;

impl DdlRules for Rules {
    fn name(&self, ident: &Ident) -> String {
        crate::dialect::mysql::naming::normalize_ident(ident)
    }

    fn label(&self, ident: &Ident) -> Label {
        Label {
            key: self.name(ident),
            spelling: ident.value.to_string(),
        }
    }

    fn unique_is_index(&self) -> bool {
        true
    }

    fn updates_to_now(&self, expr: &Expr, _data_type: Option<&DataType>) -> Result<bool, DbError> {
        let name = match expr {
            Expr::Identifier(ident) => ident.value.to_ascii_uppercase(),
            Expr::Function(call) => call.name.to_string().to_ascii_uppercase(),
            other => other.to_string().to_ascii_uppercase(),
        };
        if matches!(
            name.as_str(),
            "CURRENT_TIMESTAMP"
                | "CURRENT_TIMESTAMP()"
                | "LOCALTIME"
                | "LOCALTIME()"
                | "LOCALTIMESTAMP"
                | "LOCALTIMESTAMP()"
                | "NOW"
                | "NOW()"
        ) {
            Ok(true)
        } else {
            Err(DbError::Unsupported(format!(
                "column option `ON UPDATE {expr}` is not supported"
            )))
        }
    }

    fn data_type(&self, ast: &AstDataType) -> Result<DataType, DbError> {
        crate::dialect::mysql::types::convert_data_type(ast)
    }

    fn declared_type(&self, ast: &AstDataType) -> Option<String> {
        Some(crate::dialect::mysql::mysql_type::declared_type(ast).unwrap_or_default())
    }
}

pub fn column(column: &ColumnDef) -> Result<ColumnSpec, DbError> {
    let mut spec = lower_column(&Rules, &without_charset(column))
        .map_err(|error| named(error, &column.name.value))?;
    if let Some(data_type) = &mut spec.data_type {
        apply_charset(data_type, column, &mut spec.declared_type)?;
    }
    Ok(spec)
}

pub fn change(column: &ColumnDef) -> Result<ColumnChange, DbError> {
    let mut change = lower_change(&Rules, &without_charset(column))
        .map_err(|error| named(error, &column.name.value))?;
    if let Some(data_type) = &mut change.data_type {
        apply_charset(data_type, column, &mut change.declared_type)?;
    }
    Ok(change)
}

/// `column` without the options that belong to its type.
fn without_charset(column: &ColumnDef) -> ColumnDef {
    let mut plain = column.clone();
    plain
        .options
        .retain(|option| !names_charset(&option.option));
    plain
}

/// Whether `option` belongs to the column's type.
fn names_charset(option: &ColumnOption) -> bool {
    matches!(
        option,
        ColumnOption::CharacterSet(_) | ColumnOption::Collation(_)
    )
}

/// Put the column's name into an error about its type.
fn named(error: DbError, column: &str) -> DbError {
    match error {
        DbError::Mysql { code, message } => DbError::Mysql {
            code,
            message: message
                .replace("for column 'bit'", &format!("for column '{column}'"))
                .replace(
                    "specifier for column",
                    &format!("specifier for column '{column}'"),
                )
                .replace("big for column", &format!("big for column '{column}'"))
                .replace(
                    "strings for column",
                    &format!("strings for column {column}"),
                ),
        },
        other => other,
    }
}

/// The collation the `CHARACTER SET` and `COLLATE` of `column` give.
fn collation(column: &ColumnDef) -> Result<Option<CollationId>, DbError> {
    let (mut charset, mut collation) = (None, None);
    for option in &column.options {
        match &option.option {
            ColumnOption::CharacterSet(name) => charset = Some(charset_named(&name.value)?),
            ColumnOption::Collation(name) => collation = Some(collation_named(&name.value)?),
            _ => {}
        }
    }
    match (charset, collation) {
        (Some(charset), Some(collation)) if collation.charset() != charset => Err(DbError::Mysql {
            code: 1253,
            message: format!(
                "COLLATION '{}' is not valid for CHARACTER SET '{}'",
                collation.name(),
                charset.name()
            ),
        }),
        (_, Some(collation)) => Ok(Some(collation)),
        (Some(charset), None) => Ok(Some(charset.default_collation())),
        (None, None) => Ok(None),
    }
}

/// Give a text type its column's collation. Text in the `binary` character set
/// is bytes.
fn apply_charset(
    data_type: &mut DataType,
    column: &ColumnDef,
    declared: &mut Option<String>,
) -> Result<(), DbError> {
    let Some(chosen) = collation(column)? else {
        return Ok(());
    };
    if let DataType::Collated { collation, .. } = data_type {
        if chosen == CollationId::BINARY {
            *data_type = DataType::Bytes;
            if let Some(declared) = declared {
                *declared = declared
                    .replace("varchar", "varbinary")
                    .replace("char", "binary")
                    .replace("text", "blob");
            }
        } else {
            *collation = chosen;
        }
    }
    Ok(())
}

/// Write the character set of a table into each of its columns that names none
/// itself, where it belongs once the table is defined.
pub fn resolve_charsets(statement: &mut Statement) {
    let Statement::CreateTable(create) = statement else {
        return;
    };
    let defaults: Vec<ColumnOption> = create
        .options
        .iter()
        .filter_map(|option| {
            let name = Ident::new(option.value.clone());
            match option.name.as_str() {
                "CHARSET" => Some(ColumnOption::CharacterSet(name)),
                "COLLATE" => Some(ColumnOption::Collation(name)),
                _ => None,
            }
        })
        .collect();
    if defaults.is_empty() {
        return;
    }
    for column in &mut create.columns {
        let names_one = column
            .options
            .iter()
            .any(|option| names_charset(&option.option));
        if !names_one {
            column
                .options
                .extend(defaults.iter().cloned().map(|option| ColumnOptionDef {
                    name: None,
                    option,
                    state: ConstraintAttributes::default(),
                }));
        }
    }
}

pub fn constraint(constraint: &TableConstraint) -> Result<ConstraintSpec, DbError> {
    lower_constraint(&Rules, constraint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::ddl::IdentityKind;

    fn table(sql: &str) -> trixdb_syntax::ast::CreateTable {
        let parsed =
            crate::dialect::mysql::statement::parse(sql, trixdb_core::SqlModes::DEFAULT).unwrap();
        let Statement::CreateTable(create) = parsed.statement else {
            panic!("expected CREATE TABLE");
        };
        *create
    }

    #[test]
    fn auto_increment_and_declared_type_are_mysql_rules() {
        let create = table("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY)");
        let spec = column(&create.columns[0]).unwrap();
        assert_eq!(spec.declared_type.as_deref(), Some("int"));
        assert_eq!(
            spec.identity.map(|i| i.kind),
            Some(IdentityKind::AutoIncrement)
        );
        assert!(matches!(
            spec.constraints.as_slice(),
            [crate::frontend::ddl::ConstraintSpec::PrimaryKey { .. }]
        ));
    }

    #[test]
    fn spatial_index_lowers_with_spatial_attribute() {
        let create = table("CREATE TABLE t (g POINT NOT NULL, SPATIAL INDEX sp_g (g))");
        let spec = constraint(&create.constraints[0]).unwrap();
        let ConstraintSpec::Index(index) = spec else {
            panic!("expected an index spec");
        };
        assert!(index.attributes.spatial);
        assert!(!index.unique);
        assert!(!index.declared_constraint);
        assert_eq!(
            index
                .name
                .as_ref()
                .map(|label| label.key.to_ascii_lowercase()),
            Some("sp_g".into())
        );
        assert_eq!(index.keys.len(), 1);
    }
}

//! Account commands are executed by the engine account module. This module
//! supplies the parser-aware drop adapter for `DROP USER ... CASCADE`.

use sqlparser::ast::{Ident, ObjectName, ObjectNamePart, ObjectType};
use trixdb_core::{DbError, Dialect};
use trixdb_storage::Transaction;

use crate::LanguageState;
use crate::catalog::CatalogState;

pub use trixdb_engine::account::apply;

pub struct SqlAccountDropHost;

pub static SQL_ACCOUNT_DROP_HOST: SqlAccountDropHost = SqlAccountDropHost;

impl trixdb_engine::account::AccountDropHost for SqlAccountDropHost {
    fn drop_owned_objects(
        &self,
        txn: &mut Transaction,
        catalog: &CatalogState,
        config: &LanguageState,
        owner: &str,
        cascade: bool,
    ) -> Result<Vec<u64>, DbError> {
        let name = |schema: &str, object: &str| {
            ObjectName(vec![
                ObjectNamePart::Identifier(Ident::with_quote('"', schema)),
                ObjectNamePart::Identifier(Ident::with_quote('"', object)),
            ])
        };
        let owned = [
            (
                ObjectType::View,
                catalog
                    .views()
                    .filter(|view| view.schema == owner)
                    .map(|view| name(owner, &view.name))
                    .collect::<Vec<_>>(),
            ),
            (
                ObjectType::Table,
                catalog
                    .tables()
                    .filter(|table| table.schema == owner)
                    .map(|table| name(owner, &table.name))
                    .collect(),
            ),
            (
                ObjectType::Sequence,
                catalog
                    .sequences_list()
                    .filter(|sequence| sequence.schema == owner)
                    .map(|sequence| name(owner, &sequence.name))
                    .collect(),
            ),
        ];
        let units: Vec<_> = catalog
            .program_units()
            .filter(|unit| unit.schema == owner)
            .cloned()
            .collect();
        if !cascade && (owned.iter().any(|(_, names)| !names.is_empty()) || !units.is_empty()) {
            return Err(crate::dialect::oracle::raise::cascade_required(owner));
        }
        for unit in &units {
            crate::catalog::delete_program_unit(txn, &unit.schema, unit.kind, &unit.name);
            crate::security::purge_execute_grants(txn, &unit.schema, &unit.name)?;
        }
        let mut partitions = Vec::new();
        for (object_type, names) in owned {
            let dropped = crate::ddl::drop_object(
                txn,
                catalog,
                &LanguageState {
                    dialect: Dialect::Oracle,
                    ..config.clone()
                },
                &object_type,
                false,
                &names,
                true,
            )?;
            partitions.extend(
                dropped
                    .iter()
                    .flat_map(|object| object.physical_partitions.iter().copied()),
            );
        }
        crate::ddl::refresh_dependency_edges(txn)?;
        Ok(partitions)
    }
}

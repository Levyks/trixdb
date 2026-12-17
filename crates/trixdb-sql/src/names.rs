//! The objects a syntax tree names, resolved in the name scope it runs in.

use std::ops::ControlFlow;
use std::sync::Arc;

use sqlparser::ast::{Expr, ObjectName, Query, Visit, Visitor, visit_expressions};
use trixdb_catalog::CatalogState;
use trixdb_core::DbError;
use trixdb_ir::{ObjectKind, ObjectVersion};

use crate::dialect::{BindConfig, BindConfigExt as _};

/// The schema and object `name` denotes, before synonyms.
pub(crate) fn object(
    name: &ObjectName,
    config: &dyn BindConfig,
) -> Result<(String, String), DbError> {
    Ok(config.resolve_schema_name(&config.object_name_parts(name)?))
}

/// The table, view or other object `name` denotes, after synonyms.
pub(crate) fn resolved(
    name: &ObjectName,
    config: &dyn BindConfig,
    catalog: &CatalogState,
) -> Result<(String, String), DbError> {
    let (schema, object) = object(name, config)?;
    Ok(catalog.resolve_object_name(&schema, &object))
}

/// The entries one query's `WITH` declares.
struct WithFrame {
    names: Vec<String>,
    bodies: Vec<*const Query>,
    /// How many of `names` are in scope: an entry's body sees itself and the
    /// entries before it.
    visible: usize,
}

/// Relation names that mean an object, not a `WITH` entry in scope.
struct Relations<'a> {
    config: &'a dyn BindConfig,
    frames: Vec<WithFrame>,
    found: Vec<ObjectName>,
}

impl Relations<'_> {
    /// The entry of the innermost frame whose body `query` is.
    fn entry_of(&self, query: &Query) -> Option<usize> {
        let query: *const Query = query;
        self.frames
            .last()?
            .bodies
            .iter()
            .position(|body| std::ptr::eq(*body, query))
    }
}

impl Visitor for Relations<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        if let Some(entry) = self.entry_of(query)
            && let Some(frame) = self.frames.last_mut()
        {
            frame.visible = entry + 1;
        }
        let entries = query.with.iter().flat_map(|with| &with.cte_tables);
        self.frames.push(WithFrame {
            names: entries
                .clone()
                .map(|cte| self.config.normalize_ident(&cte.alias.name))
                .collect(),
            bodies: entries.map(|cte| std::ptr::from_ref(&*cte.query)).collect(),
            visible: 0,
        });
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _query: &Query) -> ControlFlow<()> {
        self.frames.pop();
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
        let local = match relation.0.as_slice() {
            [part] => part.as_ident().is_some_and(|ident| {
                let name = self.config.normalize_ident(ident);
                self.frames
                    .iter()
                    .any(|frame| frame.names[..frame.visible].contains(&name))
            }),
            _ => false,
        };
        if !local {
            self.found.push(relation.clone());
        }
        ControlFlow::Continue(())
    }
}

/// Every relation `tree` names, as written, without names its own `WITH`
/// clauses bind.
pub(crate) fn relations<V: Visit>(tree: &V, config: &dyn BindConfig) -> Vec<ObjectName> {
    let mut relations = Relations {
        config,
        frames: Vec::new(),
        found: Vec::new(),
    };
    let _ = tree.visit(&mut relations);
    relations.found
}

/// The sequences whose pseudocolumns `tree` reads, before synonyms.
pub(crate) fn sequences<V: Visit>(tree: &V, config: &dyn BindConfig) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let _ = visit_expressions(tree, |expr| {
        if let Expr::CompoundIdentifier(parts) = expr
            && let [prefix @ .., last] = parts.as_slice()
            && (last.value.eq_ignore_ascii_case("nextval")
                || last.value.eq_ignore_ascii_case("currval"))
        {
            let names: Vec<String> = prefix
                .iter()
                .map(|ident| config.normalize_ident(ident))
                .collect();
            if matches!(names.len(), 1 | 2) {
                found.push(config.resolve_schema_name(&names));
            }
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

/// The catalog objects these names resolve to on this cut, and the names that
/// resolve to nothing: a program is valid only while both still hold.
pub(crate) fn object_versions(
    relations: &[ObjectName],
    sequences: &[(String, String)],
    config: &dyn BindConfig,
    catalog: &CatalogState,
) -> Arc<[ObjectVersion]> {
    let generation = catalog.generation();
    let mut versions: Vec<ObjectVersion> = Vec::new();
    let mut record = |kind: ObjectKind, (schema, name): (String, String), id: Option<u32>| {
        if !versions
            .iter()
            .any(|known| known.kind == kind && known.schema == schema && known.name == name)
        {
            versions.push(ObjectVersion {
                kind,
                schema,
                name,
                object_id: id,
                definition_version: if id.is_some() { generation } else { 0 },
            });
        }
    };
    for written in relations {
        let Ok((schema, name)) = object(written, config) else {
            continue;
        };
        if catalog.resolve_synonym(&schema, &name).is_some() {
            // A synonym has no numeric id; zero keeps it apart from a name
            // that resolved to nothing.
            record(ObjectKind::Synonym, (schema.clone(), name.clone()), Some(0));
        }
        let target = catalog.resolve_object_name(&schema, &name);
        if let Some(table) = catalog.table(&target.0, &target.1) {
            record(ObjectKind::Table, target, Some(table.id));
        } else if let Some(view) = catalog.view(&target.0, &target.1) {
            record(ObjectKind::View, target, Some(view.id));
        } else if let Some(sequence) = catalog.sequence(&target.0, &target.1) {
            record(ObjectKind::Sequence, target, Some(sequence.id));
        } else {
            record(ObjectKind::Table, (schema, name), None);
        }
    }
    for (schema, name) in sequences {
        let target = catalog.resolve_object_name(schema, name);
        let id = catalog
            .sequence(&target.0, &target.1)
            .map(|sequence| sequence.id);
        record(ObjectKind::Sequence, target, id);
    }
    versions.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_statement;
    use trixdb_core::Dialect;

    fn named(sql: &str) -> Vec<String> {
        let parsed = parse_statement(sql, Dialect::Oracle, trixdb_core::SqlModes::DEFAULT).unwrap();
        relations(&parsed.statement, &crate::config::LanguageState::oracle())
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn a_with_name_hides_a_table_only_where_it_is_in_scope() {
        assert_eq!(named("WITH a AS (SELECT * FROM t) SELECT * FROM a"), ["t"]);
        // `b` is declared after `a`, so `a` reads the table of that name.
        assert_eq!(
            named("WITH a AS (SELECT * FROM b), b AS (SELECT 1 x FROM dual) SELECT * FROM a, b"),
            ["b", "dual"]
        );
        // An inner WITH does not reach the enclosing query.
        assert_eq!(
            named(
                "SELECT * FROM secret WHERE EXISTS \
                 (WITH secret AS (SELECT 1 x FROM dual) SELECT * FROM secret)"
            ),
            ["secret", "dual"]
        );
        assert_eq!(
            named("WITH a AS (SELECT 1 x FROM dual) SELECT * FROM s.a"),
            ["dual", "s.a"]
        );
    }
}

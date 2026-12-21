//! The conflict clauses of a MySQL `INSERT`.

use std::ops::ControlFlow;
use trixdb_syntax::ast::{
    AssignmentTarget, Expr, FunctionArg, FunctionArguments, Ident, Insert,
};
use trixdb_syntax::visit;
use trixdb_core::DbError;

/// The parsed form of a MySQL INSERT conflict clause before column binding.
pub enum UpsertSyntax {
    Ignore,
    Replace,
    Update {
        row_alias: Option<String>,
        assignments: Vec<UpsertAssignment>,
    },
}

pub struct UpsertAssignment {
    pub column: String,
    pub value: Expr,
}

/// Extract MySQL conflict syntax from an INSERT AST. `allow` rejects the
/// clauses before inspection when the session does not accept MySQL upsert.
pub fn upsert_syntax(insert: &Insert, allow: bool) -> Result<Option<UpsertSyntax>, DbError> {
    if insert.on_duplicate.is_none() && !insert.replace_into && !insert.ignore {
        return Ok(None);
    }
    if !allow {
        return Err(DbError::Unsupported(
            "ON DUPLICATE KEY UPDATE, REPLACE and INSERT IGNORE are MySQL syntax".into(),
        ));
    }
    let Some(assignments) = &insert.on_duplicate else {
        return Ok(Some(if insert.replace_into {
            UpsertSyntax::Replace
        } else {
            UpsertSyntax::Ignore
        }));
    };
    let row_alias = insert
        .insert_alias
        .as_ref()
        .map(|alias| crate::dialect::mysql::naming::normalize_ident(&alias.name));
    let mut parsed = Vec::with_capacity(assignments.len());
    for assignment in assignments {
        let AssignmentTarget::ColumnName(object) = &assignment.target else {
            return Err(DbError::Unsupported(
                "tuple assignments are not supported".into(),
            ));
        };
        parsed.push(UpsertAssignment {
            column: crate::dialect::mysql::naming::normalize_ident(object.last()),
            value: assignment.value.clone(),
        });
    }
    Ok(Some(UpsertSyntax::Update {
        row_alias,
        assignments: parsed,
    }))
}

/// `VALUES(c)` in `ON DUPLICATE KEY UPDATE` reads column `c` of the rejected
/// row, which the engine exposes under `rejected_row`.
pub fn rejected_row_values(mut expr: Expr, rejected_row: &str) -> Expr {
    let _ = visit::visit_expressions_mut(&mut expr, |node| {
        if let Expr::Function(function) = node
            && function.name.to_string().eq_ignore_ascii_case("VALUES")
            && let FunctionArguments::List(list) = &function.args
            && let [FunctionArg::Unnamed(Expr::Identifier(column))] =
                list.args.as_slice()
        {
            *node = Expr::CompoundIdentifier(vec![
                Ident::with_quote('`', rejected_row),
                column.clone(),
            ]);
        }
        ControlFlow::<()>::Continue(())
    });
    expr
}

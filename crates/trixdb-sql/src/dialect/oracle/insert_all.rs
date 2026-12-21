//! The multitable `INSERT ALL` / `INSERT FIRST` grammar (G14.B).

use trixdb_core::DbError;
use trixdb_syntax::ast::{Expr, ObjectName, Query};
use trixdb_syntax::visit;
use trixdb_syntax::{Kw, Parser, Tk};

#[derive(Debug, Clone)]
pub struct MultiTableIntoAst {
    pub table: ObjectName,
    pub columns: Vec<ObjectName>,
    pub values: Option<Vec<Expr>>,
}

#[derive(Debug, Clone)]
pub struct MultiTableWhenAst {
    pub condition: Expr,
    pub into_clauses: Vec<MultiTableIntoAst>,
}

#[derive(Debug, Clone)]
pub enum MultiTableInsertAst {
    Unconditional {
        into_clauses: Vec<MultiTableIntoAst>,
        source: Box<Query>,
    },
    Conditional {
        is_first: bool,
        when_clauses: Vec<MultiTableWhenAst>,
        else_clauses: Vec<MultiTableIntoAst>,
        source: Box<Query>,
    },
}

fn into_clause(parser: &mut Parser<'_>) -> Result<MultiTableIntoAst, DbError> {
    parser.expect_kw(Kw::Into)?;
    let table = parser.parse_object_name()?;
    let columns = if parser.kind() == Tk::LParen {
        parser.parenthesized(|parser| parser.parse_ident().map(ObjectName::from))?
    } else {
        Vec::new()
    };
    let values = if parser.eat_kw(Kw::Values) {
        Some(parser.parenthesized(Parser::parse_expr)?)
    } else {
        None
    };
    Ok(MultiTableIntoAst {
        table,
        columns,
        values,
    })
}

/// The `INTO` clauses at the cursor. `missing` is the error of having none.
fn into_clauses(
    parser: &mut Parser<'_>,
    missing: &str,
) -> Result<Vec<MultiTableIntoAst>, DbError> {
    let mut clauses = Vec::new();
    while parser.is_kw(Kw::Into) {
        clauses.push(into_clause(parser)?);
    }
    if clauses.is_empty() {
        return Err(DbError::Syntax(missing.into()));
    }
    Ok(clauses)
}

/// Read the statement when it is a multitable insert; the cursor stays where
/// it was for any other.
pub fn parse(parser: &mut Parser<'_>) -> Result<Option<MultiTableInsertAst>, DbError> {
    let is_first = parser.eat_kws(&[Kw::Insert, Kw::First]);
    if !is_first && !parser.eat_kws(&[Kw::Insert, Kw::All]) {
        return Ok(None);
    }
    let insert = if parser.is_kw(Kw::When) {
        let mut when_clauses = Vec::new();
        while parser.eat_kw(Kw::When) {
            let condition = parser.parse_expr()?;
            parser.expect_kw(Kw::Then)?;
            when_clauses.push(MultiTableWhenAst {
                condition,
                into_clauses: into_clauses(
                    parser,
                    "INSERT ALL/FIRST WHEN clause requires at least one INTO clause",
                )?,
            });
        }
        let else_clauses = if parser.eat_kw(Kw::Else) {
            into_clauses(
                parser,
                "INSERT ALL/FIRST ELSE clause requires at least one INTO clause",
            )?
        } else {
            Vec::new()
        };
        MultiTableInsertAst::Conditional {
            is_first,
            when_clauses,
            else_clauses,
            source: Box::new(parser.parse_query()?),
        }
    } else if is_first {
        return Err(DbError::Syntax(
            "INSERT FIRST requires at least one WHEN clause".into(),
        ));
    } else {
        MultiTableInsertAst::Unconditional {
            into_clauses: into_clauses(parser, "INSERT ALL requires at least one INTO clause")?,
            source: Box::new(parser.parse_query()?),
        }
    };
    let _ = parser.eat(Tk::Semicolon);
    if !parser.at_end() {
        return Err(DbError::Syntax(format!(
            "unexpected trailing token in multi-table INSERT: {}",
            parser.text(parser.peek())
        )));
    }
    Ok(Some(insert))
}

/// The tables a multitable insert writes and the relations it reads.
pub fn objects(ast: &MultiTableInsertAst) -> (Vec<ObjectName>, Vec<ObjectName>) {
    let mut targets = Vec::new();
    let mut sources = Vec::new();
    let mut read = |name: &ObjectName| {
        sources.push(name.clone());
        std::ops::ControlFlow::<()>::Continue(())
    };
    match ast {
        MultiTableInsertAst::Unconditional {
            into_clauses,
            source,
        } => {
            targets.extend(into_clauses.iter().map(|into| into.table.clone()));
            let _ = visit::visit_relations(source.as_ref(), &mut read);
        }
        MultiTableInsertAst::Conditional {
            when_clauses,
            else_clauses,
            source,
            ..
        } => {
            targets.extend(else_clauses.iter().map(|into| into.table.clone()));
            for when in when_clauses {
                targets.extend(when.into_clauses.iter().map(|into| into.table.clone()));
                let _ = visit::visit_relations(&when.condition, &mut read);
            }
            let _ = visit::visit_relations(source.as_ref(), &mut read);
        }
    }
    (targets, sources)
}

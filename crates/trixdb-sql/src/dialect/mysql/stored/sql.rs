//! SQL inside stored code: one statement or expression parsed from the body's
//! own text, with the names in scope turned into bind slots.
//!
//! The substitution happens on the syntax tree, where a name in expression
//! position is told apart from a column list or an alias, so the statement's
//! headings and diagnostics still come from what the author wrote.

use std::ops::ControlFlow;
use crate::frontend::walk;

use sqlparser::ast::{
    Expr as Ast, Function, FunctionArguments, Statement as AstStatement, Value as AstValue,
    VisitorMut,
};
use sqlparser::tokenizer::Token;
use trixdb_compiler_port::bind::{BindLabel, BindLayout, Occurrence};
use trixdb_core::{DataType, DbError, SqlModes};

use super::program::Read;
use crate::dialect::mysql::statement::MysqlStatement;

/// What the names of the body mean at one place.
pub trait Names {
    /// The local variable or parameter `name` is.
    fn local(&self, name: &str) -> Option<(usize, Option<DataType>)>;
    /// The row a qualified name reads, in a trigger: `OLD` or `NEW`.
    fn row_column(&self, row: &str, column: &str) -> Option<Result<Read, DbError>>;
    /// The domain of the target column a row pseudocolumn reads.
    fn row_column_type(&self, _row: &str, _column: &str) -> Option<DataType> {
        None
    }
}

struct Substitute<'a> {
    names: &'a dyn Names,
    layout: BindLayout,
    reads: Vec<Read>,
    /// Placeholders the client wrote, by occurrence.
    client: Vec<usize>,
    failed: Option<DbError>,
    /// Inside `VALUES(column)` of an upsert, which names a column.
    values_call: usize,
}

impl Substitute<'_> {
    fn slot(&mut self, read: Read, data_type: Option<DataType>) -> Ast {
        let slot = self.reads.len() as u32;
        let id = self.layout.occurrences.len() as u32;
        self.reads.push(read);
        self.layout.occurrences.push(Occurrence {
            id,
            slot,
            label: BindLabel::Anonymous,
            byte_start: 0,
            byte_end: 0,
        });
        self.layout.arity = self.reads.len();
        self.layout.declared.push(data_type);
        Ast::value(AstValue::Placeholder(BindLayout::internal_spelling(id)))
    }
}

fn is_values_call(function: &Function) -> bool {
    function.name.to_string().eq_ignore_ascii_case("VALUES")
        && matches!(function.args, FunctionArguments::List(_))
}

impl VisitorMut for Substitute<'_> {
    type Break = ();

    fn pre_visit_expr(&mut self, expr: &mut Ast) -> ControlFlow<()> {
        if let Ast::Function(function) = expr
            && is_values_call(function)
        {
            self.values_call += 1;
        }
        ControlFlow::Continue(())
    }

    fn post_visit_expr(&mut self, expr: &mut Ast) -> ControlFlow<()> {
        match expr {
            Ast::Function(function) if is_values_call(function) => self.values_call -= 1,
            Ast::Identifier(ident) if self.values_call == 0 => {
                if let Some((slot, data_type)) = self.names.local(&ident.value) {
                    *expr = self.slot(Read::Local(slot), data_type);
                }
            }
            Ast::CompoundIdentifier(parts) => {
                if let [row, column] = parts.as_slice()
                    && let Some(read) = self.names.row_column(&row.value, &column.value)
                {
                    match read {
                        Ok(read) => {
                            let data_type = self.names.row_column_type(&row.value, &column.value);
                            *expr = self.slot(read, data_type);
                        }
                        Err(error) => {
                            self.failed = Some(error);
                            return ControlFlow::Break(());
                        }
                    }
                }
            }
            Ast::Value(value) => {
                if let AstValue::Placeholder(text) = &value.value
                    && let Some(id) = BindLayout::decode_internal(text)
                    && let Some(bind) = self.client.get(id as usize).copied()
                {
                    *expr = self.slot(Read::Bind(bind), None);
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

/// The statement with the names in scope replaced, and what its slots read.
fn substitute(
    mut parsed: MysqlStatement,
    names: &dyn Names,
) -> Result<(MysqlStatement, Vec<Read>), DbError> {
    let mut pass = Substitute {
        names,
        client: parsed
            .bind_layout
            .occurrences
            .iter()
            .map(|occurrence| occurrence.slot as usize)
            .collect(),
        layout: BindLayout::default(),
        reads: Vec::new(),
        failed: None,
        values_call: 0,
    };
    let _ = walk::visit_mut(&mut parsed.statement, &mut pass);
    if let Some(error) = pass.failed {
        return Err(error);
    }
    parsed.bind_layout = pass.layout;
    Ok((parsed, pass.reads))
}

/// Parse the statement `text` of a body.
pub fn statement(
    text: &str,
    modes: SqlModes,
    names: &dyn Names,
) -> Result<(MysqlStatement, Vec<Read>), DbError> {
    substitute(crate::dialect::mysql::statement::parse(text, modes)?, names)
}

/// Parse the expression `text` as the one cell of a query.
pub fn expression(
    text: &str,
    modes: SqlModes,
    names: &dyn Names,
) -> Result<(MysqlStatement, Vec<Read>), DbError> {
    let mut parsed = crate::dialect::mysql::statement::parse(&format!("SELECT ({text})"), modes)?;
    let expr = single_item(&mut parsed.statement)
        .ok_or_else(|| super::lex::syntax_error(text, text.len()))?;
    if let Ast::Nested(inner) = expr {
        *expr = (**inner).clone();
    }
    substitute(parsed, names)
}

/// The expression a one-item `SELECT` projects.
pub fn single_item(statement: &mut AstStatement) -> Option<&mut Ast> {
    use sqlparser::ast::{SelectItem, SetExpr};
    let AstStatement::Query(query) = statement else {
        return None;
    };
    let SetExpr::Select(select) = query.body.as_mut() else {
        return None;
    };
    match select.projection.as_mut_slice() {
        [SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }] => Some(expr),
        _ => None,
    }
}

/// `text` with the tokens of one range blanked out, keeping every offset.
pub fn without(text: &str, from: usize, to: usize) -> String {
    let mut kept = String::with_capacity(text.len());
    kept.push_str(&text[..from]);
    kept.extend(
        text[from..to]
            .bytes()
            .map(|byte| if byte == b'\n' { '\n' } else { ' ' }),
    );
    kept.push_str(&text[to..]);
    kept
}

/// Whether a token is a placeholder the client may write.
pub fn is_placeholder(token: &Token) -> bool {
    matches!(token, Token::Placeholder(_))
}

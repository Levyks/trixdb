//! The port between the shared expression binder and the frontends' vendor
//! lowering. The binder implements [`LowerHost`]; each frontend turns its own
//! syntax into closed IR operations through it, by static dispatch.

use sqlparser::ast::{
    DuplicateTreatment, Expr, Function, FunctionArg, FunctionArgExpr, FunctionArguments,
    ObjectName, Query,
};
use trixdb_core::{DbError, Value};
use trixdb_ir::Scope;
use trixdb_ir::expr::{BoundExpr, JsonFunc, ScalarFunc, WindowOrderKey};

/// A value of the statement or the session. The binder reads it once per
/// execution, as a runtime slot when the program is reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionValue {
    /// The statement clock as a timestamp without zone.
    Clock,
    /// The same, cut to this many fraction digits.
    ClockTruncated(u8),
    /// The statement clock in UTC with its zone.
    UtcZonedClock,
    /// The statement clock in the session zone.
    SessionZonedClock,
    UserName,
    UserId,
    CurrentSchema,
    TimeZone,
    LastInsertId,
    RowCount,
    FoundRows,
    ConnectionId,
}

pub trait LowerHost {
    /// Bind an operand with the shared binder.
    fn bind(&mut self, expr: &Expr, scope: &Scope) -> Result<BoundExpr, DbError>;

    /// Read a resolved input column as the session presents it. Frontends use
    /// this when one of their constructs expands columns itself, rather than
    /// binding an identifier the shared binder can see.
    fn column_read(&self, index: usize, column: &trixdb_ir::ScopeColumn) -> BoundExpr {
        BoundExpr::column(index, column.data_type.clone(), column.declared.clone())
    }

    fn session_value(&mut self, value: SessionValue) -> BoundExpr;

    /// Whether the vendor extensions of the language are hidden.
    fn strict_vendor(&self) -> bool;

    /// The session user's name, for a value composed at bind time.
    fn user_name(&self) -> &str;

    /// The current schema, for a value composed at bind time.
    fn schema_name(&self) -> &str;

    /// The current schema when the client chose one.
    fn selected_schema(&self) -> Option<&str>;

    /// Whether the text is a stored column default, whose compiled form is
    /// reused by later statements and other sessions.
    fn defining(&self) -> bool;

    /// The statement clock in microseconds, baked into the plan, which then
    /// is not reusable.
    fn baked_instant(&mut self) -> i64;

    /// Declare that a value read now is baked into the plan.
    fn mark_unreusable(&mut self);

    /// The value of the system variable `@@name`, which is read now.
    fn system_variable(&mut self, name: &str) -> Result<Value, DbError>;

    /// The settings of a MySQL session.
    fn mysql(&self) -> &trixdb_ir::mysql::Settings;

    /// The variables (`@name`) of a MySQL session.
    fn user_variables(&self) -> &trixdb_ir::mysql::UserVariables;

    /// `MATCH (columns) AGAINST (query)`; `args` are the query and the columns.
    fn full_text(
        &mut self,
        mode: trixdb_ir::mysql::MatchMode,
        args: Vec<BoundExpr>,
        scope: &Scope,
    ) -> Result<BoundExpr, DbError>;

    /// `inner` read from the parent row of a hierarchical condition.
    fn prior(&mut self, inner: &Expr) -> Result<BoundExpr, DbError>;

    /// The hidden column a hierarchical query adds for a path expression.
    fn hierarchy_column(&self, written: &Expr, scope: &Scope) -> Result<BoundExpr, DbError>;

    /// The session's `DATE` conversion format, when altered.
    fn date_format(&self) -> Option<&str>;

    /// The session's `TIMESTAMP` conversion format, when altered.
    fn timestamp_format(&self) -> Option<&str>;

    /// A session parameter, or its default.
    fn parameter(&self, name: &str) -> Option<&str>;

    /// A session parameter the session has altered.
    fn altered_parameter(&self, name: &str) -> Option<&str>;

    /// The vendor release the text is written for.
    fn release(&self) -> trixdb_core::Release;

    /// The session time zone as it is written: a region or an offset.
    fn time_zone(&self) -> String;

    /// The ordinal of `expr` in the query block's GROUP BY list, when grouped
    /// expression matching is active and `expr` matches one exactly.
    fn grouping_index(&self, _expr: &BoundExpr) -> Option<usize> {
        None
    }

    /// Whether the query block being bound has super-aggregate grouping sets.
    fn grouping_is_rollup(&self) -> bool {
        false
    }

    /// The positional arguments of a call; `*` is skipped.
    fn arguments(&mut self, function: &Function, scope: &Scope) -> Result<Vec<BoundExpr>, DbError> {
        let FunctionArguments::List(list) = &function.args else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for arg in &list.args {
            let expr = match arg {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => expr,
                FunctionArg::Unnamed(FunctionArgExpr::Wildcard) => continue,
                _ => {
                    return Err(DbError::Unsupported(
                        "named or wildcard function arguments are not supported here".into(),
                    ));
                }
            };
            out.push(self.bind(expr, scope)?);
        }
        Ok(out)
    }
}

/// The qualifier of a two-part call name, and the upper-cased last part.
/// Builtin names are keywords in every frontend.
pub fn call_name(function: &Function) -> Option<(Option<&str>, String)> {
    let name = function.name.0.last()?.as_ident()?.value.to_uppercase();
    let qualifier = match function.name.0.as_slice() {
        [qualifier, _] => qualifier.as_ident().map(|ident| ident.value.as_str()),
        _ => None,
    };
    Some((qualifier, name))
}

/// Refuse the clauses of a JSON call a frontend does not lower.
pub fn reject_json_clauses(function: &Function, name: &str) -> Result<(), DbError> {
    match &function.args {
        FunctionArguments::List(list) if !list.clauses.is_empty() => Err(DbError::Unsupported(
            format!("{name} clauses (RETURNING, ON ERROR, wrappers) are not supported"),
        )),
        _ => Ok(()),
    }
}

/// A JSON call without vendor clauses.
pub fn json_call(
    func: JsonFunc,
    arity: (usize, usize),
    name: &str,
    args: Vec<BoundExpr>,
) -> Result<BoundExpr, DbError> {
    if args.len() < arity.0 || args.len() > arity.1 {
        return Err(DbError::TypeMismatch(format!(
            "wrong number of arguments to {name}"
        )));
    }
    Ok(BoundExpr::scalar(ScalarFunc::Json(func), args))
}

pub fn string_literal(value: impl Into<String>) -> BoundExpr {
    BoundExpr::literal(Value::Varchar(value.into()))
}

/// The parts every ordered aggregate is written with.
pub struct OrderedCall {
    pub args: Vec<BoundExpr>,
    /// The `WITHIN GROUP (ORDER BY ...)` keys.
    pub keys: Vec<WindowOrderKey>,
    pub distinct: bool,
}

/// Bind the shared parts of an ordered aggregate; `nulls_first` is the
/// frontend's default placement for a descending or ascending key.
pub fn ordered_call<H: LowerHost + ?Sized>(
    host: &mut H,
    function: &Function,
    name: &str,
    scope: &Scope,
    nulls_first: impl Fn(bool) -> bool,
) -> Result<OrderedCall, DbError> {
    if function.filter.is_some() || function.null_treatment.is_some() {
        return Err(DbError::Unsupported(format!(
            "{name} with FILTER or NULL treatment is not supported"
        )));
    }
    let args = host.arguments(function, scope)?;
    let keys = function
        .within_group
        .iter()
        .map(|key| {
            let desc = key.options.asc == Some(false);
            Ok(WindowOrderKey {
                expr: host.bind(&key.expr, scope)?,
                desc,
                nulls_first: key.options.nulls_first.unwrap_or_else(|| nulls_first(desc)),
            })
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    let distinct = matches!(
        &function.args,
        FunctionArguments::List(list)
            if matches!(list.duplicate_treatment, Some(DuplicateTreatment::Distinct))
    );
    Ok(OrderedCall {
        args,
        keys,
        distinct,
    })
}

/// How a table's rows can be addressed in place of their `ROWID`.
#[derive(Debug, Clone)]
pub struct RowAddress {
    /// The table's name, which qualifies its pseudocolumn.
    pub table: String,
    /// Primary key columns, or the hidden row counter.
    pub key: Vec<String>,
    /// Function-indexed expressions, squeezed and upper-cased, with the hidden
    /// column holding each.
    pub indexed: Vec<(String, String)>,
}

/// What a query rewrite reads about the relations a `FROM` entry names.
pub trait RelationShapes {
    /// The column names of a table or view.
    fn column_names(&self, name: &ObjectName) -> Option<Vec<String>>;

    /// The row address of a table that has one.
    fn row_address(&self, name: &ObjectName) -> Option<RowAddress>;

    /// The column names `query` returns.
    fn output_columns(&self, query: &Query) -> Result<Vec<String>, DbError>;
}

/// The row address of a base table: its key columns and indexed expressions.
pub fn table_row_address(
    catalog: &trixdb_catalog::CatalogState,
    def: &trixdb_catalog::TableDef,
) -> Option<RowAddress> {
    let key: Vec<String> = if def.primary_key.is_empty() {
        def.columns
            .iter()
            .filter(|c| c.hidden && c.name == "_ROWID")
            .map(|c| c.name.clone())
            .collect()
    } else {
        def.primary_key
            .iter()
            .map(|&i| def.columns[i].name.clone())
            .collect()
    };
    let indexed: Vec<(String, String)> = def
        .columns
        .iter()
        .filter(|c| c.hidden && c.name.starts_with(trixdb_catalog::FUNCTION_INDEX_PREFIX))
        .filter_map(|c| {
            let sql = catalog.column_generated_expr(def.id, &c.name)?;
            Some((
                sql.chars()
                    .filter(|ch| !ch.is_whitespace())
                    .flat_map(char::to_uppercase)
                    .collect(),
                c.name.clone(),
            ))
        })
        .collect();
    (!key.is_empty() || !indexed.is_empty()).then(|| RowAddress {
        table: def.name.clone(),
        key,
        indexed,
    })
}

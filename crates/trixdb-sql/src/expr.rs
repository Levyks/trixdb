//! Expression binding, type inference, and SQL three-valued evaluation.

use rust_decimal::Decimal;
use sqlparser::ast::{
    BinaryOperator, CaseWhen, CastKind, DataType as AstDataType, Expr, FunctionArg,
    FunctionArgExpr, FunctionArguments, Ident, UnaryOperator, Value as AstValue,
};
use trixdb_core::{DataType, DbError, Row, Value};

use crate::config::{Dialect, SessionConfig};
use crate::datetime::{now_micros, parse_timestamp, parse_timestamp_with_format};
use crate::ident::normalize_ident;
use crate::values::{
    NumericOp, coerce_value, convert_data_type, hex_decode, negate_numeric, numeric_binary,
    value_to_display_string,
};

/// A column visible to the binder. Column ordering is row ordering.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopeColumn {
    pub name: String,
    pub qualifier: Option<String>,
    pub data_type: DataType,
    pub hidden: bool,
}

impl ScopeColumn {
    pub fn new(
        name: impl Into<String>,
        qualifier: Option<String>,
        data_type: DataType,
        hidden: bool,
    ) -> Self {
        Self {
            name: name.into(),
            qualifier,
            data_type,
            hidden,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scope {
    pub columns: Vec<ScopeColumn>,
}

impl Scope {
    pub fn empty_row() -> Self {
        Self::default()
    }

    pub fn merge(&self, other: &Self) -> Self {
        let mut columns = self.columns.clone();
        columns.extend(other.columns.iter().cloned());
        Self { columns }
    }

    pub fn resolve(&self, qualifier: Option<&str>, name: &str) -> Result<usize, DbError> {
        let mut matches = Vec::new();
        for (idx, column) in self.columns.iter().enumerate() {
            if column.name != name {
                continue;
            }
            if let Some(qualifier) = qualifier
                && column.qualifier.as_deref() != Some(qualifier)
            {
                continue;
            }
            matches.push(idx);
        }
        // Hidden columns (merged USING-key copies, internal identity) lose
        // ties against visible ones: the visible shape is what unqualified
        // resolution means. Several visible or several hidden matches stay
        // genuinely ambiguous.
        let visible: Vec<usize> = matches
            .iter()
            .copied()
            .filter(|index| !self.columns[*index].hidden)
            .collect();
        let effective = if visible.len() == 1 {
            &visible
        } else {
            &matches
        };
        match effective.len() {
            0 => Err(DbError::ColumnNotFound(match qualifier {
                Some(q) => format!("{q}.{name}"),
                None => name.to_string(),
            })),
            1 => Ok(effective[0]),
            _ if qualifier.is_none() => Err(DbError::ColumnNotFound(format!(
                "ambiguous column reference `{name}`"
            ))),
            _ => Err(DbError::ColumnNotFound(format!(
                "ambiguous qualified column reference `{name}`"
            ))),
        }
    }

    pub fn column_meta(&self, include_hidden: bool) -> Vec<trixdb_core::ColumnMeta> {
        self.columns
            .iter()
            .filter(|column| include_hidden || !column.hidden)
            .map(|column| {
                trixdb_core::ColumnMeta::new(column.name.clone(), column.data_type.clone(), true)
            })
            .collect()
    }
}

/// Whether a sequence reference allocates (`NEXTVAL`) or reads the current
/// session value (`CURRVAL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceOp {
    Next,
    Current,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BoundExpr {
    Literal(Value),
    /// Unresolved-at-eval sequence pseudocolumn reference. Binding produces
    /// these only in legal positions; the execution pipeline resolves the
    /// catalog identity and materializes per-row values into literals before
    /// synchronous evaluation (Q2.2). Evaluating one directly is an internal
    /// error.
    SequenceRef {
        /// Catalog identity filled in by resolution; `None` until then.
        sequence_id: Option<u32>,
        schema: String,
        name: String,
        op: SequenceOp,
    },
    Column {
        index: usize,
        data_type: DataType,
    },
    /// Scalar subquery placeholder. Binding captures the subquery AST into
    /// the binder's side table and emits this marker; the planner probe-plans
    /// the capture, rewrites every marker into an ordinary column reference
    /// against the subquery-eval operator's appended values, and only then
    /// is the expression evaluable. Evaluating one directly is an internal
    /// error — exactly like SequenceRef.
    ScalarSubquery {
        slot: usize,
        data_type: DataType,
    },
    /// Demand-driven scalar subquery reference: self-contained expression
    /// node produced by the planner's rewrite pass. Carrying the shared
    /// evaluator inside the expression makes evaluation lazy by construction
    /// — the subquery runs exactly when a consuming expression demands the
    /// value, so CASE/COALESCE branches that are never selected never run
    /// their subquery (Oracle-verified short-circuit semantics). The
    /// appended-column machinery does not exist for these.
    ScalarSubqueryEval {
        slot: usize,
        data_type: DataType,
        evaluator: std::sync::Arc<crate::executor::ScalarSubqueryEvaluator>,
    },
    Unary {
        op: UnaryOperator,
        expr: Box<BoundExpr>,
    },
    Binary {
        left: Box<BoundExpr>,
        op: BinaryOperator,
        right: Box<BoundExpr>,
    },
    IsNull {
        expr: Box<BoundExpr>,
        negated: bool,
    },
    IsBool {
        expr: Box<BoundExpr>,
        value: bool,
        negated: bool,
    },
    Between {
        expr: Box<BoundExpr>,
        negated: bool,
        low: Box<BoundExpr>,
        high: Box<BoundExpr>,
    },
    InList {
        expr: Box<BoundExpr>,
        list: Vec<BoundExpr>,
        negated: bool,
    },
    Like {
        expr: Box<BoundExpr>,
        negated: bool,
        pattern: Box<BoundExpr>,
        case_insensitive: bool,
        escape_char: Option<char>,
    },
    Scalar {
        func: ScalarFunc,
        args: Vec<BoundExpr>,
    },
    Cast {
        expr: Box<BoundExpr>,
        data_type: DataType,
    },
    Case {
        operand: Option<Box<BoundExpr>>,
        conditions: Vec<(BoundExpr, BoundExpr)>,
        else_result: Option<Box<BoundExpr>>,
    },
    Aggregate(AggregateSpec),
    AggregateRef(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarFunc {
    Nvl,
    Coalesce,
    Upper,
    Lower,
    Length,
    ToDate,
    ToChar,
    Concat(ConcatMode),
    Substr,
    Decode,
    Trunc,
}

/// NULL propagation for the CONCAT builtin, fixed at bind time from the
/// session dialect (D3.3): Oracle treats one NULL operand as the empty
/// string and yields NULL only when every operand is NULL, while MySQL
/// propagates any NULL to the result. The evaluator itself is dialect-free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConcatMode {
    OracleNullAsEmpty,
    MysqlPropagateNull,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateFunc {
    Count,
    Sum,
    Min,
    Max,
    Avg,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AggregateSpec {
    pub func: AggregateFunc,
    /// `None` represents `COUNT(*)`.
    pub arg: Option<Box<BoundExpr>>,
    pub distinct: bool,
}

fn bind_like_escape_char(
    escape_char: Option<&sqlparser::ast::ValueWithSpan>,
) -> Result<Option<char>, DbError> {
    let Some(escape_char) = escape_char else {
        return Ok(None);
    };
    let text = match &escape_char.value {
        AstValue::SingleQuotedString(text)
        | AstValue::DoubleQuotedString(text)
        | AstValue::EscapedStringLiteral(text)
        | AstValue::UnicodeStringLiteral(text)
        | AstValue::NationalStringLiteral(text) => text.as_str(),
        AstValue::QuoteDelimitedStringLiteral(text)
        | AstValue::NationalQuoteDelimitedStringLiteral(text) => text.value.as_str(),
        other => {
            return Err(DbError::TypeMismatch(format!(
                "LIKE ESCAPE must be a one-character string, got `{other}`"
            )));
        }
    };
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Ok(Some(ch)),
        _ => Err(DbError::TypeMismatch(
            "LIKE ESCAPE must be exactly one character".into(),
        )),
    }
}

/// A scalar subquery captured during binding: the raw query AST plus the
/// column scope visible at the capture position. Correlated references
/// inside the subquery resolve against this scope when the subquery is
/// planned; per-row evaluation substitutes the row's own values.
#[derive(Debug, Clone)]
pub struct ScalarSubqueryCapture {
    pub query: Box<sqlparser::ast::Query>,
    pub outer_scope: Scope,
    /// EXISTS evaluation: row presence is the whole semantics, so per-row
    /// evaluation stops at the first row instead of raising the multi-row
    /// single-row-subquery error. Set when the capture comes from an
    /// `EXISTS` predicate whose projection was rewritten to a constant.
    pub first_row_only: bool,
}

#[derive(Clone)]
pub struct Binder<'a> {
    binds: &'a [Value],
    config: &'a SessionConfig,
    /// Lexical slot assignment fixed at parse time. The binder never
    /// allocates positions: every placeholder already carries an internal
    /// occurrence id, and this map is the only way to resolve it.
    layout: &'a crate::params::BindLayout,
    /// Scalar subqueries captured during binding, in slot order. The planner
    /// drains this table after binding projection expressions.
    pub scalar_subqueries: Vec<ScalarSubqueryCapture>,
    /// Position gate: scalar subquery evaluation machinery exists only in
    /// the projection pipeline, so the planner enables capture strictly
    /// while binding projection expressions. Everywhere else the honest
    /// unsupported error fires at bind time.
    pub allow_scalar_subqueries: bool,
    /// CONNECT BY PRIOR scope and concatenation shift. Set by the planner
    /// strictly while binding the connect condition: ordinary references
    /// resolve against the candidate-child scope, while a PRIOR subtree
    /// binds here and every column index in it shifts past the child half
    /// of the concatenated evaluation row.
    pub prior_scope: Option<(Scope, usize)>,
    /// Outer scope chain for binding a subquery body: when a column
    /// reference misses the inner scope, resolution cascades here and the
    /// hit substitutes a literal — the row value when evaluating, NULL when
    /// probe-planning. `used_outer` records whether any correlation fired,
    /// which decides caching.
    pub outer_scope: Option<Scope>,
    pub outer_values: Option<std::sync::Arc<Vec<Value>>>,
    pub used_outer: bool,
    /// Sequence pseudocolumn references (`seq.NEXTVAL`/`seq.CURRVAL`) are
    /// legal only in a final projection or DML value position (Q2.2). Every
    /// other binding context — predicates, grouping, ordering, joins —
    /// leaves this false so references are rejected at bind time.
    pub allow_sequence_refs: bool,
    /// One stable UTC instant in microseconds for the whole statement
    /// (D3.3). NOW()/SYSDATE/SYSTIMESTAMP substitute this exact value at
    /// bind time so every row and every occurrence in the statement agree.
    /// Captured once when the binder is constructed; clones share it. The
    /// one-shot plan architecture makes binder construction part of the
    /// statement boundary — prepared-plan caching (P2) must re-capture per
    /// execution and is documented in the roadmap ledger.
    statement_instant: i64,
}

/// A typed builtin primitive with its arity contract, resolved once per
/// dialect through the registry below (D3.3). Dialects never share a flat
/// namespace: Oracle spellings are unreachable in MySQL sessions and vice
/// versa, so a wrong-dialect function fails at bind time rather than
/// silently executing with the wrong semantics.
#[derive(Debug, Clone, Copy)]
struct BuiltinDef {
    min_args: usize,
    max_args: usize,
    kind: BuiltinKind,
}

#[derive(Debug, Clone, Copy)]
enum BuiltinKind {
    /// An ordinary row-evaluated scalar primitive.
    Scalar(ScalarFunc),
    /// A statement-clock reading substituted as a literal at bind time.
    StatementTimestamp,
}

fn builtin_def(dialect: Dialect, name: &str) -> Option<BuiltinDef> {
    const fn scalar(func: ScalarFunc, min_args: usize, max_args: usize) -> BuiltinDef {
        BuiltinDef {
            min_args,
            max_args,
            kind: BuiltinKind::Scalar(func),
        }
    }
    const fn clock() -> BuiltinDef {
        BuiltinDef {
            min_args: 0,
            max_args: 0,
            kind: BuiltinKind::StatementTimestamp,
        }
    }
    // Functions common to both dialects of the shared embedded subset.
    let common = match name {
        "COALESCE" => Some(scalar(ScalarFunc::Coalesce, 1, usize::MAX)),
        "UPPER" => Some(scalar(ScalarFunc::Upper, 1, 1)),
        "LOWER" => Some(scalar(ScalarFunc::Lower, 1, 1)),
        "LENGTH" => Some(scalar(ScalarFunc::Length, 1, 1)),
        // SUBSTR/SUBSTRING share 1-based positioning with negative counts
        // from the end across both supported dialects.
        "SUBSTR" | "SUBSTRING" => Some(scalar(ScalarFunc::Substr, 2, 3)),
        _ => None,
    };
    if common.is_some() {
        return common;
    }
    match dialect {
        Dialect::Oracle => match name {
            "NVL" => Some(scalar(ScalarFunc::Nvl, 2, 2)),
            // DECODE(expr, search, result, ..., default?) — variadic
            // search-equality switching, an Oracle-only idiom with no
            // MySQL analogue.
            "DECODE" => Some(scalar(ScalarFunc::Decode, 3, usize::MAX)),
            "SYSDATE" | "SYSTIMESTAMP" | "CURRENT_TIMESTAMP" => Some(clock()),
            "TO_DATE" => Some(scalar(ScalarFunc::ToDate, 1, 2)),
            "TRUNC" => Some(scalar(ScalarFunc::Trunc, 1, 2)),
            "TO_CHAR" => Some(scalar(ScalarFunc::ToChar, 1, 2)),
            "CONCAT" => Some(scalar(
                ScalarFunc::Concat(ConcatMode::OracleNullAsEmpty),
                2,
                2,
            )),
            _ => None,
        },
        Dialect::MySql => match name {
            // IFNULL is the MySQL spelling of the same two-argument null
            // coalescing primitive; the name maps to one primitive once.
            "IFNULL" => Some(scalar(ScalarFunc::Nvl, 2, 2)),
            // NOW() is one stable UTC statement instant. Precision arguments
            // are outside the current timestamp domain and rejected through
            // the arity contract below.
            "NOW" => Some(clock()),
            "CONCAT" => Some(scalar(
                ScalarFunc::Concat(ConcatMode::MysqlPropagateNull),
                1,
                usize::MAX,
            )),
            _ => None,
        },
    }
}

impl<'a> Binder<'a> {
    pub fn new(
        binds: &'a [Value],
        config: &'a SessionConfig,
        layout: &'a crate::params::BindLayout,
    ) -> Self {
        Self {
            allow_sequence_refs: false,
            binds,
            config,
            layout,
            scalar_subqueries: Vec::new(),
            allow_scalar_subqueries: false,
            prior_scope: None,
            outer_scope: None,
            outer_values: None,
            used_outer: false,
            statement_instant: now_micros(),
        }
    }

    pub fn dialect(&self) -> Dialect {
        self.config.dialect
    }

    /// The statement clock reading substituted for NOW()/SYSDATE/
    /// SYSTIMESTAMP: one stable UTC instant shared by every occurrence and
    /// every row of the executing statement (D3.3).
    fn statement_timestamp(&self) -> BoundExpr {
        BoundExpr::Literal(Value::Timestamp(self.statement_instant))
    }

    pub fn bind(&mut self, expr: &Expr, scope: &Scope) -> Result<BoundExpr, DbError> {
        match expr {
            Expr::Identifier(ident) => self.bind_identifier(ident, scope),
            Expr::CompoundIdentifier(parts) => self.bind_compound_identifier(parts, scope),
            Expr::Nested(inner) => self.bind(inner, scope),
            Expr::Subquery(query) => {
                if !self.allow_scalar_subqueries {
                    return Err(DbError::Unsupported(
                        "scalar subqueries are only supported in projection positions".into(),
                    ));
                }
                let slot = self.scalar_subqueries.len();
                self.scalar_subqueries.push(ScalarSubqueryCapture {
                    query: query.clone(),
                    outer_scope: scope.clone(),
                    first_row_only: false,
                });
                // Type is refined by the planner's probe-plan rewrite before
                // any consumer can observe it.
                Ok(BoundExpr::ScalarSubquery {
                    slot,
                    data_type: DataType::Varchar { max_len: None },
                })
            }
            Expr::Exists { subquery, negated } => {
                if !self.allow_scalar_subqueries {
                    return Err(DbError::Unsupported(
                        "EXISTS subqueries are only supported in projection and WHERE positions"
                            .into(),
                    ));
                }
                // EXISTS semantics reduce to row presence. Evaluation is
                // presence-based (see first_row_only in SubqueryEvalExec), so
                // the projection values themselves are irrelevant — except
                // that projection shape can change CARDINALITY: an ungrouped
                // aggregate query produces exactly one row even over empty
                // input, DISTINCT/GROUP BY collapse rows and HAVING filters
                // them. Flat row-multiplying queries keep their input
                // cardinality under any projection, so rewriting those to a
                // constant is semantics-preserving and skips evaluating
                // projection expressions that row presence never consumes.
                // Anything cardinality-affecting keeps its original
                // projection unmodified.
                let mut query = (**subquery).clone();
                let sqlparser::ast::SetExpr::Select(select) = query.body.as_mut() else {
                    return Err(DbError::Unsupported(
                        "EXISTS over set operations is not supported".into(),
                    ));
                };
                let flat_projection = !select.distinct.is_some()
                    && select.having.is_none()
                    && matches!(
                        &select.group_by,
                        sqlparser::ast::GroupByExpr::Expressions(exprs, _) if exprs.is_empty()
                    )
                    && select.projection.iter().all(|item| match item {
                        sqlparser::ast::SelectItem::UnnamedExpr(expr)
                        | sqlparser::ast::SelectItem::ExprWithAlias { expr, .. } => {
                            !crate::expr::ast_contains_function_call(expr)
                        }
                        _ => false,
                    });
                if flat_projection {
                    select.projection = vec![sqlparser::ast::SelectItem::UnnamedExpr(
                        Expr::Value(sqlparser::ast::ValueWithSpan {
                            value: sqlparser::ast::Value::Number("1".into(), false),
                            span: sqlparser::tokenizer::Span::empty(),
                        }),
                    )];
                }
                let slot = self.scalar_subqueries.len();
                self.scalar_subqueries.push(ScalarSubqueryCapture {
                    query: Box::new(query),
                    outer_scope: scope.clone(),
                    first_row_only: true,
                });
                // EXISTS == the rewritten scalar IS NOT NULL; NOT EXISTS
                // inverts. Both ride the ordinary IsNull machinery.
                Ok(BoundExpr::IsNull {
                    expr: Box::new(BoundExpr::ScalarSubquery {
                        slot,
                        data_type: DataType::Int64,
                    }),
                    negated: !*negated,
                })
            }
            Expr::Prior(inner) => {
                let Some((prior_scope, shift)) = self.prior_scope.clone() else {
                    return Err(DbError::Unsupported(
                        "PRIOR cannot be nested and is only valid inside a CONNECT BY condition"
                            .into(),
                    ));
                };
                // Nested PRIOR has no meaning in Oracle: clearing the scope
                // while binding the operand makes a second PRIOR error out
                // instead of silently shifting twice.
                let saved = self.prior_scope.take();
                let bound = self.bind(inner, &prior_scope);
                self.prior_scope = saved;
                shift_bound_columns(bound?, shift)
            }
            Expr::OuterJoin(_) => Err(DbError::Unsupported(
                "Oracle (+) outer-join syntax is not supported; use ANSI OUTER JOIN".into(),
            )),
            Expr::Value(value) => self.bind_literal(value),
            Expr::TypedString(typed) => {
                let raw = typed
                    .value
                    .value
                    .clone()
                    .into_string()
                    .ok_or_else(|| DbError::Syntax("typed literal must be a string".into()))?;
                match typed.data_type {
                    AstDataType::Date
                    | AstDataType::Timestamp(_, _)
                    | AstDataType::TimestampNtz(_) => {
                        Ok(BoundExpr::Literal(Value::Timestamp(parse_timestamp(&raw)?)))
                    }
                    _ => {
                        let target = convert_data_type(&typed.data_type, self.config.dialect)?;
                        let coerced = coerce_value(self.normalize_string(raw), &target)?;
                        Ok(BoundExpr::Literal(coerced))
                    }
                }
            }
            Expr::UnaryOp { op, expr } => Ok(BoundExpr::Unary {
                op: *op,
                expr: Box::new(self.bind(expr, scope)?),
            }),
            Expr::BinaryOp { left, op, right } => {
                // `||` is Oracle concatenation syntax. MySQL's PIPES_AS_CONCAT
                // sql mode is outside the supported subset, so the operator
                // is rejected explicitly rather than silently applying Oracle
                // NULL-as-empty semantics in a MySQL session (D3.3).
                if matches!(op, BinaryOperator::StringConcat)
                    && matches!(self.config.dialect, Dialect::MySql)
                {
                    return Err(DbError::Unsupported(
                        "the `||` operator is not supported in MySQL mode; use CONCAT".into(),
                    ));
                }
                Ok(BoundExpr::Binary {
                    left: Box::new(self.bind(left, scope)?),
                    op: op.clone(),
                    right: Box::new(self.bind(right, scope)?),
                })
            }
            Expr::IsNull(inner) => Ok(BoundExpr::IsNull {
                expr: Box::new(self.bind(inner, scope)?),
                negated: false,
            }),
            Expr::IsNotNull(inner) => Ok(BoundExpr::IsNull {
                expr: Box::new(self.bind(inner, scope)?),
                negated: true,
            }),
            Expr::IsTrue(inner) => Ok(BoundExpr::IsBool {
                expr: Box::new(self.bind(inner, scope)?),
                value: true,
                negated: false,
            }),
            Expr::IsNotTrue(inner) => Ok(BoundExpr::IsBool {
                expr: Box::new(self.bind(inner, scope)?),
                value: true,
                negated: true,
            }),
            Expr::IsFalse(inner) => Ok(BoundExpr::IsBool {
                expr: Box::new(self.bind(inner, scope)?),
                value: false,
                negated: false,
            }),
            Expr::IsNotFalse(inner) => Ok(BoundExpr::IsBool {
                expr: Box::new(self.bind(inner, scope)?),
                value: false,
                negated: true,
            }),
            Expr::Between {
                expr: inner,
                negated,
                low,
                high,
            } => Ok(BoundExpr::Between {
                expr: Box::new(self.bind(inner, scope)?),
                negated: *negated,
                low: Box::new(self.bind(low, scope)?),
                high: Box::new(self.bind(high, scope)?),
            }),
            Expr::InList {
                expr: inner,
                list,
                negated,
            } => Ok(BoundExpr::InList {
                expr: Box::new(self.bind(inner, scope)?),
                list: list
                    .iter()
                    .map(|item| self.bind(item, scope))
                    .collect::<Result<Vec<_>, _>>()?,
                negated: *negated,
            }),
            Expr::Like {
                negated,
                expr: inner,
                pattern,
                escape_char,
                ..
            } => Ok(BoundExpr::Like {
                expr: Box::new(self.bind(inner, scope)?),
                negated: *negated,
                pattern: Box::new(self.bind(pattern, scope)?),
                case_insensitive: false,
                escape_char: bind_like_escape_char(escape_char.as_ref())?,
            }),
            Expr::ILike {
                negated,
                expr: inner,
                pattern,
                escape_char,
                ..
            } => Ok(BoundExpr::Like {
                expr: Box::new(self.bind(inner, scope)?),
                negated: *negated,
                pattern: Box::new(self.bind(pattern, scope)?),
                case_insensitive: true,
                escape_char: bind_like_escape_char(escape_char.as_ref())?,
            }),
            Expr::Function(function) => self.bind_function(function, scope),
            Expr::Cast {
                kind,
                expr: inner,
                data_type,
                ..
            } => {
                if matches!(kind, CastKind::TryCast | CastKind::SafeCast) {
                    return Err(DbError::Unsupported("TRY_CAST is not supported".into()));
                }
                Ok(BoundExpr::Cast {
                    expr: Box::new(self.bind(inner, scope)?),
                    data_type: convert_data_type(data_type, self.config.dialect)?,
                })
            }
            Expr::Case {
                operand,
                conditions,
                else_result,
                ..
            } => {
                let operand = operand
                    .as_ref()
                    .map(|expr| self.bind(expr, scope).map(Box::new))
                    .transpose()?;
                let mut bound_conditions = Vec::with_capacity(conditions.len());
                for CaseWhen { condition, result } in conditions {
                    bound_conditions
                        .push((self.bind(condition, scope)?, self.bind(result, scope)?));
                }
                Ok(BoundExpr::Case {
                    operand,
                    conditions: bound_conditions,
                    else_result: else_result
                        .as_ref()
                        .map(|expr| self.bind(expr, scope).map(Box::new))
                        .transpose()?,
                })
            }
            Expr::Substring {
                expr: inner,
                substring_from,
                substring_for,
                ..
            } => {
                // sqlparser renders SUBSTR(x, p[, n]) — including the driver
                // metadata idiom — as a dedicated node rather than a
                // function call. Semantics are the shared 1-based primitive.
                let mut args = vec![self.bind(inner, scope)?];
                match substring_from {
                    Some(from) => args.push(self.bind(from, scope)?),
                    None => {
                        return Err(DbError::Unsupported(
                            "SUBSTRING without a position is not supported".into(),
                        ));
                    }
                }
                if let Some(for_len) = substring_for {
                    args.push(self.bind(for_len, scope)?);
                }
                Ok(BoundExpr::Scalar {
                    func: ScalarFunc::Substr,
                    args,
                })
            }
            other => Err(DbError::Unsupported(format!(
                "unsupported expression `{other}`"
            ))),
        }
    }

    fn bind_identifier(&mut self, ident: &Ident, scope: &Scope) -> Result<BoundExpr, DbError> {
        let name = normalize_ident(ident, self.config.dialect);
        if ident.quote_style.is_none() && matches!(self.config.dialect, Dialect::Oracle) {
            match name.as_str() {
                "SYSDATE" => {
                    return Ok(self.statement_timestamp());
                }
                "SYSTIMESTAMP" => {
                    return Ok(self.statement_timestamp());
                }
                _ => {}
            }
        }
        let index = scope.resolve(None, &name)?;
        Ok(BoundExpr::Column {
            index,
            data_type: scope.columns[index].data_type.clone(),
        })
    }

    /// Correlate a reference against the outer scope chain when binding a
    /// subquery body. The hit substitutes the row value as a literal — the
    /// engine's literal-baking architecture makes per-row re-planning the
    /// evaluation mechanism, so correlation is exactly value substitution.
    /// Probe planning passes no values and substitutes NULL purely for
    /// shape validation; `used_outer` records that correlation exists.
    fn resolve_outer(
        &mut self,
        qualifier: Option<&str>,
        name: &str,
    ) -> Result<Option<BoundExpr>, DbError> {
        let Some(outer) = self.outer_scope.clone() else {
            return Ok(None);
        };

        let Ok(index) = outer.resolve(qualifier, name) else {
            return Ok(None);
        };
        self.used_outer = true;
        let value = self
            .outer_values
            .as_ref()
            .and_then(|values| values.get(index).cloned())
            .unwrap_or(Value::Null);
        Ok(Some(BoundExpr::Literal(value)))
    }

    /// Bind `seq.NEXTVAL`/`seq.CURRVAL` against the catalog. The reference
    /// captures the sequence identity (id + schema + name) at bind time;
    /// allocation happens per qualifying row at the final projection or DML
    /// point, never during binding (Q2.2).
    fn bind_sequence_reference(&mut self, normalized: &[String]) -> Result<BoundExpr, DbError> {
        if !self.allow_sequence_refs {
            return Err(DbError::Unsupported(
                "sequence references are only supported in a final projection or DML value position"
                    .into(),
            ));
        }
        if matches!(self.config.dialect, crate::config::Dialect::MySql) {
            return Err(DbError::Unsupported(
                "sequence pseudocolumns are Oracle-only syntax".into(),
            ));
        }
        let terminal = normalized.last().expect("terminal checked").as_str();
        let sequence_parts = &normalized[..normalized.len() - 1];
        let (schema, name) = match sequence_parts {
            [name] => (self.config.schema.clone(), name.clone()),
            [schema, name] => (schema.clone(), name.clone()),
            _ => {
                return Err(DbError::Unsupported(
                    "sequence references support at most schema.sequence".into(),
                ));
            }
        };
        // The catalog lookup requires planner context the binder does not
        // carry; resolution happens in a dedicated pass over the bound tree
        // (resolve_sequence_refs) before execution.
        Ok(BoundExpr::SequenceRef {
            sequence_id: None,
            schema,
            name,
            op: if terminal == "NEXTVAL" {
                SequenceOp::Next
            } else {
                SequenceOp::Current
            },
        })
    }

    fn bind_compound_identifier(
        &mut self,
        parts: &[Ident],
        scope: &Scope,
    ) -> Result<BoundExpr, DbError> {
        if parts.len() == 1 {
            return self.bind_identifier(&parts[0], scope);
        }
        let normalized = parts
            .iter()
            .map(|part| normalize_ident(part, self.config.dialect))
            .collect::<Vec<_>>();
        if normalized
            .last()
            .is_some_and(|part| part == "NEXTVAL" || part == "CURRVAL")
        {
            return self.bind_sequence_reference(&normalized);
        }
        let (qualifier, column) = match normalized.as_slice() {
            [qualifier, column] => (qualifier.clone(), column.clone()),
            [schema, table, column] => (format!("{schema}.{table}"), column.clone()),
            _ => {
                return Err(DbError::Unsupported(
                    "too many qualification parts in column reference".into(),
                ));
            }
        };
        // Prefer exact alias qualification, but accept schema.table qualification.
        let resolved = scope.resolve(Some(&qualifier), &column).or_else(|_| {
            let alias = qualifier
                .rsplit('.')
                .next()
                .unwrap_or(&qualifier)
                .to_string();
            scope.resolve(Some(&alias), &column)
        });
        match resolved {
            Ok(index) => Ok(BoundExpr::Column {
                index,
                data_type: scope.columns[index].data_type.clone(),
            }),
            Err(err) => {
                let alias = qualifier
                    .rsplit('.')
                    .next()
                    .unwrap_or(&qualifier)
                    .to_string();
                if let Some(bound) = self.resolve_outer(Some(&alias), &column)? {
                    return Ok(bound);
                }
                Err(err)
            }
        }
    }

    fn bind_literal(
        &mut self,
        value: &sqlparser::ast::ValueWithSpan,
    ) -> Result<BoundExpr, DbError> {
        let value = match &value.value {
            AstValue::Number(text, _) => {
                if !text.contains(['.', 'e', 'E']) {
                    if let Ok(v) = text.parse::<i64>() {
                        Value::Int64(v)
                    } else {
                        Value::Decimal(crate::numeric::parse_exact_decimal(text)?)
                    }
                } else {
                    // Exact conversion only: plain parsing rounds input with
                    // too many significant digits, which can silently make
                    // unequal literals compare equal — including in keys and
                    // index bounds (finding D). Scientific notation is
                    // normalized by exact decimal-point movement, never by
                    // arithmetic that could round.
                    Value::Decimal(crate::numeric::parse_exact_decimal(text)?)
                }
            }
            AstValue::SingleQuotedString(s)
            | AstValue::DoubleQuotedString(s)
            | AstValue::EscapedStringLiteral(s)
            | AstValue::UnicodeStringLiteral(s)
            | AstValue::NationalStringLiteral(s) => self.normalize_string(s.clone()),
            AstValue::QuoteDelimitedStringLiteral(s)
            | AstValue::NationalQuoteDelimitedStringLiteral(s) => {
                self.normalize_string(s.value.clone())
            }
            AstValue::HexStringLiteral(s) => Value::Bytes(hex_decode(s)?),
            AstValue::Boolean(v) => Value::Bool(*v),
            AstValue::Null => Value::Null,
            AstValue::Placeholder(text) => self.bind_value_for_placeholder(text)?,
            other => {
                return Err(DbError::Unsupported(format!(
                    "unsupported literal `{other}`"
                )));
            }
        };
        Ok(BoundExpr::Literal(value))
    }

    fn normalize_string(&self, value: String) -> Value {
        if self.config.empty_string_as_null && value.is_empty() {
            Value::Null
        } else {
            Value::Varchar(value)
        }
    }

    fn bind_value_for_placeholder(&mut self, text: &str) -> Result<Value, DbError> {
        let id = crate::params::BindLayout::decode_internal(text).ok_or_else(|| {
            DbError::Internal(format!(
                "placeholder `{text}` was not assigned a lexical occurrence at parse time"
            ))
        })?;
        let occurrence = self.layout.occurrence(id).ok_or_else(|| {
            DbError::Internal(format!("unknown bind occurrence id {id} in this statement"))
        })?;
        let index = occurrence.slot as usize;
        let Some(value) = self.binds.get(index) else {
            let label = match &occurrence.label {
                crate::params::BindLabel::Numbered(number) => format!(":{number}"),
                crate::params::BindLabel::Named { spelling, .. } => spelling.clone(),
                crate::params::BindLabel::Anonymous => "?".to_string(),
            };
            return Err(DbError::TypeMismatch(format!(
                "bind `{label}` requires value at index {index}, but only {} values were supplied",
                self.binds.len()
            )));
        };
        Ok(match value {
            Value::Varchar(s) if self.config.empty_string_as_null && s.is_empty() => Value::Null,
            other => other.clone(),
        })
    }

    fn bind_function(
        &mut self,
        function: &sqlparser::ast::Function,
        scope: &Scope,
    ) -> Result<BoundExpr, DbError> {
        let Some(name_part) = function.name.0.last().and_then(|part| part.as_ident()) else {
            return Err(DbError::Unsupported("dynamic function name".into()));
        };
        // Function names are case-insensitive keywords in both dialects. In
        // particular, MySQL-style lower-case identifier folding must not make
        // built-in functions unreachable.
        let name = name_part.value.to_uppercase();
        if function.over.is_some() {
            return Err(DbError::Unsupported(format!(
                "window function `{name}` is not supported"
            )));
        }

        if matches!(name.as_str(), "COUNT" | "SUM" | "MIN" | "MAX" | "AVG") {
            let func = match name.as_str() {
                "COUNT" => AggregateFunc::Count,
                "SUM" => AggregateFunc::Sum,
                "MIN" => AggregateFunc::Min,
                "MAX" => AggregateFunc::Max,
                _ => AggregateFunc::Avg,
            };
            let mut args = self.function_args(function, scope)?;
            let wildcard = function_arg_is_wildcard(function);
            if wildcard {
                if func != AggregateFunc::Count {
                    return Err(DbError::TypeMismatch(format!(
                        "{name}(*) is only valid for COUNT"
                    )));
                }
                args.clear();
            }
            let expected = usize::from(func != AggregateFunc::Count || !wildcard);
            if args.len() != expected && !(func == AggregateFunc::Count && args.len() <= 1) {
                return Err(DbError::TypeMismatch(format!(
                    "{name} expects {} argument(s), got {}",
                    expected,
                    args.len()
                )));
            }
            let distinct = matches!(
                &function.args,
                FunctionArguments::List(list)
                    if matches!(list.duplicate_treatment, Some(sqlparser::ast::DuplicateTreatment::Distinct))
            );
            return Ok(BoundExpr::Aggregate(AggregateSpec {
                func,
                arg: args.pop().map(Box::new),
                distinct,
            }));
        }

        // SYS_CONTEXT resolves session-fixed values at bind time — the
        // current schema cannot change mid-statement, so a literal is the
        // exact semantics. Keys the engine cannot answer truthfully are an
        // honest unsupported error, mirroring Oracle's ORA-02003 for an
        // invalid parameter rather than inventing values.
        if name == "SYS_CONTEXT" && matches!(self.config.dialect, Dialect::Oracle) {
            let args = self.function_args(function, scope)?;
            if args.len() != 2 {
                return Err(DbError::TypeMismatch(
                    "SYS_CONTEXT expects 2 arguments".into(),
                ));
            }
            let literal_string = |expr: &BoundExpr| -> Result<String, DbError> {
                match expr {
                    BoundExpr::Literal(Value::Varchar(text)) => Ok(text.to_uppercase()),
                    _ => Err(DbError::Unsupported(
                        "SYS_CONTEXT arguments must be string literals".into(),
                    )),
                }
            };
            let namespace = literal_string(&args[0])?;
            let key = literal_string(&args[1])?;
            if namespace != "USERENV" {
                return Err(DbError::Unsupported(format!(
                    "SYS_CONTEXT namespace `{namespace}` is not supported"
                )));
            }
            return match key.as_str() {
                "CURRENT_SCHEMA" | "SESSION_USER" | "CURRENT_USER" | "SESSION_SCHEMA" => {
                    Ok(BoundExpr::Literal(Value::Varchar(self.config.schema.clone())))
                }
                other => Err(DbError::Unsupported(format!(
                    "SYS_CONTEXT parameter `{other}` is not supported"
                ))),
            };
        }

        let args = self.function_args(function, scope)?;
        let Some(def) = builtin_def(self.config.dialect, &name) else {
            return Err(DbError::Unsupported(format!(
                "unsupported scalar function `{name}`"
            )));
        };
        if args.len() < def.min_args || args.len() > def.max_args {
            return Err(DbError::TypeMismatch(format!(
                "wrong number of arguments to `{name}`"
            )));
        }
        match def.kind {
            BuiltinKind::StatementTimestamp => Ok(self.statement_timestamp()),
            BuiltinKind::Scalar(func) => Ok(BoundExpr::Scalar { func, args }),
        }
    }

    fn function_args(
        &mut self,
        function: &sqlparser::ast::Function,
        scope: &Scope,
    ) -> Result<Vec<BoundExpr>, DbError> {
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

fn function_arg_is_wildcard(function: &sqlparser::ast::Function) -> bool {
    match &function.args {
        FunctionArguments::List(list) => list.args.iter().any(|arg| {
            matches!(
                arg,
                FunctionArg::Unnamed(FunctionArgExpr::Wildcard)
                    | FunctionArg::Unnamed(FunctionArgExpr::QualifiedWildcard(_))
            )
        }),
        _ => false,
    }
}

impl BoundExpr {
    pub fn eval(&self, row: &Row, aggregate_values: Option<&[Value]>) -> Result<Value, DbError> {
        match self {
            Self::Literal(value) => Ok(value.clone()),
            Self::SequenceRef { schema, name, .. } => Err(DbError::Internal(format!(
                "sequence reference {schema}.{name} reached scalar evaluation unresolved"
            ))),
            Self::ScalarSubquery { slot, .. } => Err(DbError::Internal(format!(
                "scalar subquery slot {slot} reached scalar evaluation without planner rewrite"
            ))),
            Self::ScalarSubqueryEval {
                slot, evaluator, ..
            } => evaluator.eval_slot(*slot, row),
            Self::Column { index, .. } => row.values.get(*index).cloned().ok_or_else(|| {
                DbError::Internal(format!("row column index {index} out of bounds"))
            }),
            Self::Unary { op, expr } => {
                let value = expr.eval(row, aggregate_values)?;
                match op {
                    UnaryOperator::Minus => negate_numeric(&value),
                    UnaryOperator::Plus => Ok(value),
                    UnaryOperator::Not | UnaryOperator::BangNot => match value.truthy() {
                        Some(v) => Ok(Value::Bool(!v)),
                        None if value.is_null() => Ok(Value::Null),
                        None => Err(DbError::TypeMismatch("NOT requires a boolean value".into())),
                    },
                    _ => Err(DbError::Unsupported(format!(
                        "unsupported unary operator `{op}`"
                    ))),
                }
            }
            Self::Binary { left, op, right } => {
                let a = left.eval(row, aggregate_values)?;
                let b = right.eval(row, aggregate_values)?;
                eval_binary(&a, op, &b)
            }
            Self::IsNull { expr, negated } => {
                let is_null = expr.eval(row, aggregate_values)?.is_null();
                Ok(Value::Bool(if *negated { !is_null } else { is_null }))
            }
            Self::IsBool {
                expr,
                value,
                negated,
            } => {
                let v = expr.eval(row, aggregate_values)?;
                let result = match v.truthy() {
                    Some(actual) => actual == *value,
                    None => false,
                };
                Ok(Value::Bool(if *negated { !result } else { result }))
            }
            Self::Between {
                expr,
                negated,
                low,
                high,
            } => {
                let value = expr.eval(row, aggregate_values)?;
                let low = low.eval(row, aggregate_values)?;
                let high = high.eval(row, aggregate_values)?;
                let lower = compare_sql_values(&value, &low)?;
                let upper = compare_sql_values(&value, &high)?;
                let result = match (lower, upper) {
                    (Some(lo), Some(hi)) => {
                        Some(lo != std::cmp::Ordering::Less && hi != std::cmp::Ordering::Greater)
                    }
                    _ => None,
                };
                Ok(match result {
                    Some(v) => Value::Bool(if *negated { !v } else { v }),
                    None => Value::Null,
                })
            }
            Self::InList {
                expr,
                list,
                negated,
            } => {
                let needle = expr.eval(row, aggregate_values)?;
                let mut saw_null = needle.is_null();
                let mut found = false;
                for item in list {
                    let candidate = item.eval(row, aggregate_values)?;
                    match compare_sql_values(&needle, &candidate)? {
                        Some(std::cmp::Ordering::Equal) => found = true,
                        None => saw_null = true,
                        _ => {}
                    }
                }
                if found {
                    Ok(Value::Bool(!*negated))
                } else if saw_null {
                    Ok(Value::Null)
                } else {
                    Ok(Value::Bool(*negated))
                }
            }
            Self::Like {
                expr,
                negated,
                pattern,
                case_insensitive,
                escape_char,
            } => {
                let value = expr.eval(row, aggregate_values)?;
                let pattern = pattern.eval(row, aggregate_values)?;
                match (&value, &pattern) {
                    (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                    (Value::Varchar(value), Value::Varchar(pattern)) => {
                        let matched = like_match(value, pattern, *case_insensitive, *escape_char);
                        Ok(Value::Bool(if *negated { !matched } else { matched }))
                    }
                    _ => Err(DbError::TypeMismatch(
                        "LIKE requires string operands".into(),
                    )),
                }
            }
            Self::Scalar { func, args } => eval_scalar(*func, args, row, aggregate_values),
            Self::Cast { expr, data_type } => {
                coerce_value(expr.eval(row, aggregate_values)?, data_type)
            }
            Self::Case {
                operand,
                conditions,
                else_result,
            } => {
                let operand_value = operand
                    .as_ref()
                    .map(|expr| expr.eval(row, aggregate_values))
                    .transpose()?;
                for (condition, result) in conditions {
                    let matched = if let Some(operand_value) = &operand_value {
                        let condition = condition.eval(row, aggregate_values)?;
                        compare_sql_values(operand_value, &condition)?
                            == Some(std::cmp::Ordering::Equal)
                    } else {
                        condition.eval(row, aggregate_values)?.truthy() == Some(true)
                    };
                    if matched {
                        return result.eval(row, aggregate_values);
                    }
                }
                match else_result {
                    Some(expr) => expr.eval(row, aggregate_values),
                    None => Ok(Value::Null),
                }
            }
            Self::Aggregate(_) => Err(DbError::Internal(
                "aggregate evaluated outside aggregate executor".into(),
            )),
            Self::AggregateRef(index) => aggregate_values
                .and_then(|values| values.get(*index))
                .cloned()
                .ok_or_else(|| DbError::Internal("aggregate reference out of bounds".into())),
        }
    }

    pub fn data_type(&self) -> DataType {
        match self {
            Self::SequenceRef { .. } => DataType::Int64,
            Self::Literal(value) => match value {
                Value::Null => DataType::Varchar { max_len: None },
                Value::Bool(_) => DataType::Bool,
                Value::Int64(_) => DataType::Int64,
                Value::Float64(_) => DataType::Float64,
                Value::Decimal(_) => DataType::Decimal {
                    precision: None,
                    scale: None,
                },
                Value::Varchar(_) => DataType::Varchar { max_len: None },
                Value::Timestamp(_) => DataType::Timestamp,
                Value::Bytes(_) => DataType::Bytes,
            },
            Self::Column { data_type, .. } => data_type.clone(),
            Self::ScalarSubqueryEval { data_type, .. } => data_type.clone(),
            Self::Unary { op, expr } => match op {
                UnaryOperator::Not | UnaryOperator::BangNot => DataType::Bool,
                _ => expr.data_type(),
            },
            Self::Binary { left, op, right } => match op {
                BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq
                | BinaryOperator::Lt
                | BinaryOperator::LtEq
                | BinaryOperator::And
                | BinaryOperator::Or => DataType::Bool,
                BinaryOperator::StringConcat => DataType::Varchar { max_len: None },
                BinaryOperator::Plus
                | BinaryOperator::Minus
                | BinaryOperator::Multiply
                | BinaryOperator::Divide
                | BinaryOperator::Modulo => {
                    if matches!(left.data_type(), DataType::Float64)
                        || matches!(right.data_type(), DataType::Float64)
                    {
                        DataType::Float64
                    } else if matches!(left.data_type(), DataType::Decimal { .. })
                        || matches!(right.data_type(), DataType::Decimal { .. })
                        || matches!(op, BinaryOperator::Divide)
                    {
                        DataType::Decimal {
                            precision: None,
                            scale: None,
                        }
                    } else {
                        DataType::Int64
                    }
                }
                _ => DataType::Varchar { max_len: None },
            },
            Self::IsNull { .. }
            | Self::IsBool { .. }
            | Self::Between { .. }
            | Self::InList { .. }
            | Self::Like { .. } => DataType::Bool,
            Self::Scalar { func, args } => match func {
                ScalarFunc::Nvl | ScalarFunc::Coalesce => args
                    .first()
                    .map_or(DataType::Varchar { max_len: None }, BoundExpr::data_type),
                ScalarFunc::Upper
                | ScalarFunc::Lower
                | ScalarFunc::Concat(_)
                | ScalarFunc::ToChar
                | ScalarFunc::Substr => DataType::Varchar { max_len: None },
                // DECODE's result type is the type of its first result
                // argument — Oracle's rule.
                ScalarFunc::Decode => args
                    .get(2)
                    .map_or(DataType::Varchar { max_len: None }, BoundExpr::data_type),
                ScalarFunc::Length => DataType::Int64,
                ScalarFunc::ToDate => DataType::Date,
                ScalarFunc::Trunc => {
                    let input = args
                        .first()
                        .map_or(DataType::Varchar { max_len: None }, BoundExpr::data_type);
                    if input.is_temporal() {
                        DataType::Date
                    } else {
                        input
                    }
                }
            },
            Self::ScalarSubquery { data_type, .. } => data_type.clone(),
            Self::Cast { data_type, .. } => data_type.clone(),
            Self::Case {
                conditions,
                else_result,
                ..
            } => conditions
                .first()
                .map(|(_, result)| result.data_type())
                .or_else(|| else_result.as_ref().map(|expr| expr.data_type()))
                .unwrap_or(DataType::Varchar { max_len: None }),
            Self::Aggregate(spec) => match spec.func {
                AggregateFunc::Count => DataType::Int64,
                AggregateFunc::Sum | AggregateFunc::Avg => DataType::Decimal {
                    precision: None,
                    scale: None,
                },
                AggregateFunc::Min | AggregateFunc::Max => spec
                    .arg
                    .as_ref()
                    .map_or(DataType::Varchar { max_len: None }, |arg| arg.data_type()),
            },
            Self::AggregateRef(_) => DataType::Varchar { max_len: None },
        }
    }
}

fn eval_binary(left: &Value, op: &BinaryOperator, right: &Value) -> Result<Value, DbError> {
    use std::cmp::Ordering;
    match op {
        BinaryOperator::Eq => Ok(match compare_sql_values(left, right)? {
            Some(Ordering::Equal) => Value::Bool(true),
            Some(_) => Value::Bool(false),
            None => Value::Null,
        }),
        BinaryOperator::NotEq => Ok(match compare_sql_values(left, right)? {
            Some(Ordering::Equal) => Value::Bool(false),
            Some(_) => Value::Bool(true),
            None => Value::Null,
        }),
        BinaryOperator::Gt | BinaryOperator::GtEq | BinaryOperator::Lt | BinaryOperator::LtEq => {
            let Some(ordering) = compare_sql_values(left, right)? else {
                return Ok(Value::Null);
            };
            let result = match op {
                BinaryOperator::Gt => ordering == Ordering::Greater,
                BinaryOperator::GtEq => ordering != Ordering::Less,
                BinaryOperator::Lt => ordering == Ordering::Less,
                BinaryOperator::LtEq => ordering != Ordering::Greater,
                _ => unreachable!(),
            };
            Ok(Value::Bool(result))
        }
        BinaryOperator::And => match (left.truthy(), right.truthy()) {
            (Some(false), _) | (_, Some(false)) => Ok(Value::Bool(false)),
            (Some(true), Some(true)) => Ok(Value::Bool(true)),
            (None, _) | (_, None) if left.is_null() || right.is_null() => Ok(Value::Null),
            _ => Err(DbError::TypeMismatch(
                "AND requires boolean operands".into(),
            )),
        },
        BinaryOperator::Or => match (left.truthy(), right.truthy()) {
            (Some(true), _) | (_, Some(true)) => Ok(Value::Bool(true)),
            (Some(false), Some(false)) => Ok(Value::Bool(false)),
            (None, _) | (_, None) if left.is_null() || right.is_null() => Ok(Value::Null),
            _ => Err(DbError::TypeMismatch("OR requires boolean operands".into())),
        },
        BinaryOperator::Plus => numeric_binary(left, right, NumericOp::Add),
        BinaryOperator::Minus => numeric_binary(left, right, NumericOp::Sub),
        BinaryOperator::Multiply => numeric_binary(left, right, NumericOp::Mul),
        BinaryOperator::Divide => numeric_binary(left, right, NumericOp::Div),
        BinaryOperator::Modulo => numeric_binary(left, right, NumericOp::Mod),
        BinaryOperator::StringConcat => {
            if left.is_null() && right.is_null() {
                return Ok(Value::Null);
            }
            let a = if left.is_null() {
                String::new()
            } else {
                value_to_display_string(left)
            };
            let b = if right.is_null() {
                String::new()
            } else {
                value_to_display_string(right)
            };
            Ok(Value::Varchar(format!("{a}{b}")))
        }
        _ => Err(DbError::Unsupported(format!(
            "unsupported binary operator `{op}`"
        ))),
    }
}

/// Compare values with Oracle-style implicit conversion for common
/// string/number/timestamp combinations.
/// Oracle/MySQL shared SUBSTR semantics: positions are 1-based, zero is
/// treated as one, negative positions count back from the end of the
/// string, and the length argument (when present) truncates the result.

/// Extract the digit-count argument of numeric TRUNC. Counts are clamped to
/// +-64: beyond that range the truncated outcome no longer depends on the
/// exact count, and the clamp keeps every downstream scale computation in
/// guaranteed-non-overflowing territory. Omission is the caller's concern —
/// this only runs when a second argument was actually supplied.

/// Conservative AST scan: true when the expression tree contains any
/// function call. The EXISTS capture uses it to decide whether rewriting a
/// projection to a constant is cardinality-safe — aggregate calls collapse
/// cardinality, and misclassifying a scalar call only forgoes a minor
/// optimization, never correctness.
pub fn ast_contains_function_call(expr: &Expr) -> bool {
    let mut found = false;
    let _ = sqlparser::ast::visit_expressions(expr, |e| {
        if matches!(e, Expr::Function(_)) {
            found = true;
        }
        std::ops::ControlFlow::<(), ()>::Continue(())
    });
    found
}

fn trunc_digit_count(second: &Option<Value>) -> Result<i64, DbError> {
    let raw = match second {
        None => 0,
        Some(Value::Int64(v)) => *v,
        Some(Value::Decimal(v)) => {
            // Fractional counts truncate toward zero before use, and counts
            // beyond the clamp range saturate rather than narrow.
            let truncated = v.trunc();
            if truncated > rust_decimal::Decimal::from(64i64) {
                return Ok(64);
            }
            if truncated < rust_decimal::Decimal::from(-64i64) {
                return Ok(-64);
            }
            truncated.to_string().parse::<i64>().map_err(|_| {
                DbError::TypeMismatch("TRUNC digit count is outside the integer domain".into())
            })?
        }
        Some(Value::Float64(v)) if v.is_finite() => {
            if *v > 64.0 {
                return Ok(64);
            }
            if *v < -64.0 {
                return Ok(-64);
            }
            v.trunc() as i64
        }
        Some(other) => {
            return Err(DbError::TypeMismatch(format!(
                "TRUNC numeric digit count must be numeric, got {other:?}"
            )));
        }
    };
    Ok(raw.clamp(-64, 64))
}

fn substr_oracle(text: &str, position: i64, length: Option<i64>) -> String {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len() as i64;
    let start = if position < 0 {
        (len + position).max(0)
    } else {
        (position - 1).max(0)
    };
    if start >= len {
        return String::new();
    }
    let end = match length {
        Some(l) if l >= 0 => (start + l).min(len),
        Some(_) => start,
        None => len,
    };
    chars[start as usize..end as usize].iter().collect()
}

pub fn compare_sql_values(
    left: &Value,
    right: &Value,
) -> Result<Option<std::cmp::Ordering>, DbError> {
    if let Some(ordering) = left.cmp_sql(right) {
        return Ok(Some(ordering));
    }
    if left.is_null() || right.is_null() {
        return Ok(None);
    }

    let numeric_kind = |value: &Value| {
        matches!(
            value,
            Value::Int64(_) | Value::Decimal(_) | Value::Float64(_)
        )
    };
    if numeric_kind(left)
        && matches!(right, Value::Varchar(_))
        && let Some(converted) = parse_numeric_like(right, left)
    {
        return Ok(left.cmp_sql(&converted));
    }
    if numeric_kind(right)
        && matches!(left, Value::Varchar(_))
        && let Some(converted) = parse_numeric_like(left, right)
    {
        return Ok(converted.cmp_sql(right));
    }
    if matches!(left, Value::Timestamp(_))
        && matches!(right, Value::Varchar(_))
        && let Ok(ts) = parse_timestamp(match right {
            Value::Varchar(s) => s,
            _ => unreachable!(),
        })
    {
        return Ok(left.cmp_sql(&Value::Timestamp(ts)));
    }
    if matches!(right, Value::Timestamp(_))
        && matches!(left, Value::Varchar(_))
        && let Ok(ts) = parse_timestamp(match left {
            Value::Varchar(s) => s,
            _ => unreachable!(),
        })
    {
        return Ok(Value::Timestamp(ts).cmp_sql(right));
    }
    Err(DbError::TypeMismatch(format!(
        "cannot compare {left:?} with {right:?}"
    )))
}

fn parse_numeric_like(value: &Value, model: &Value) -> Option<Value> {
    let Value::Varchar(text) = value else {
        return None;
    };
    match model {
        Value::Int64(_) => text.trim().parse::<i64>().ok().map(Value::Int64),
        Value::Decimal(_) => text.trim().parse::<Decimal>().ok().map(Value::Decimal),
        Value::Float64(_) => text.trim().parse::<f64>().ok().map(Value::Float64),
        _ => None,
    }
}

fn eval_scalar(
    func: ScalarFunc,
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    match func {
        ScalarFunc::Nvl => {
            let first = args[0].eval(row, aggregate_values)?;
            if !first.is_null() {
                Ok(first)
            } else {
                args[1].eval(row, aggregate_values)
            }
        }
        ScalarFunc::Coalesce => {
            for arg in args {
                let value = arg.eval(row, aggregate_values)?;
                if !value.is_null() {
                    return Ok(value);
                }
            }
            Ok(Value::Null)
        }
        ScalarFunc::Upper | ScalarFunc::Lower => {
            let value = args[0].eval(row, aggregate_values)?;
            match value {
                Value::Null => Ok(Value::Null),
                Value::Varchar(s) => Ok(Value::Varchar(if func == ScalarFunc::Upper {
                    s.to_uppercase()
                } else {
                    s.to_lowercase()
                })),
                other => Err(DbError::TypeMismatch(format!(
                    "string function requires VARCHAR, got {other:?}"
                ))),
            }
        }
        ScalarFunc::Length => match args[0].eval(row, aggregate_values)? {
            Value::Null => Ok(Value::Null),
            Value::Varchar(s) => Ok(Value::Int64(s.chars().count() as i64)),
            Value::Bytes(v) => Ok(Value::Int64(v.len() as i64)),
            other => Err(DbError::TypeMismatch(format!(
                "LENGTH requires VARCHAR or RAW, got {other:?}"
            ))),
        },
        ScalarFunc::Concat(mode) => {
            let mut pieces = Vec::with_capacity(args.len());
            let mut any_non_null = false;
            for arg in args {
                let value = arg.eval(row, aggregate_values)?;
                match value {
                    Value::Null => {
                        if matches!(mode, ConcatMode::MysqlPropagateNull) {
                            return Ok(Value::Null);
                        }
                        pieces.push(String::new());
                    }
                    other => {
                        any_non_null = true;
                        pieces.push(value_to_display_string(&other));
                    }
                }
            }
            if !any_non_null && matches!(mode, ConcatMode::OracleNullAsEmpty) {
                return Ok(Value::Null);
            }
            Ok(Value::Varchar(pieces.concat()))
        }
        ScalarFunc::Substr => {
            let value = args[0].eval(row, aggregate_values)?;
            let Value::Varchar(text) = value else {
                if value.is_null() {
                    return Ok(Value::Null);
                }
                return Err(DbError::TypeMismatch(format!(
                    "SUBSTR requires a string input, got {value:?}"
                )));
            };
            let position = match args[1].eval(row, aggregate_values)? {
                Value::Int64(v) => v,
                Value::Decimal(v) => v.trunc().try_into().unwrap_or(0),
                Value::Null => return Ok(Value::Null),
                other => {
                    return Err(DbError::TypeMismatch(format!(
                        "SUBSTR position must be numeric, got {other:?}"
                    )));
                }
            };
            let length = if args.len() == 3 {
                match args[2].eval(row, aggregate_values)? {
                    Value::Int64(v) => Some(v),
                    Value::Decimal(v) => Some(v.trunc().try_into().unwrap_or(0)),
                    Value::Null => return Ok(Value::Null),
                    other => {
                        return Err(DbError::TypeMismatch(format!(
                            "SUBSTR length must be numeric, got {other:?}"
                        )));
                    }
                }
            } else {
                None
            };
            Ok(Value::Varchar(substr_oracle(&text, position, length)))
        }
        ScalarFunc::Decode => {
            let target = args[0].eval(row, aggregate_values)?;
            // (search, result) pairs fill indices 1.., and a trailing
            // default exists exactly when the total count is even.
            let pair_count = (args.len() - 1) / 2;
            for pair in 0..pair_count {
                let index = 1 + pair * 2;
                let search = args[index].eval(row, aggregate_values)?;
                // Oracle DECODE equality: NULL equals NULL, otherwise the
                // ordinary SQL comparison domains apply.
                let equal = if target.is_null() && search.is_null() {
                    true
                } else {
                    matches!(
                        compare_sql_values(&target, &search)?,
                        Some(std::cmp::Ordering::Equal)
                    )
                };
                if equal {
                    return args[index + 1].eval(row, aggregate_values);
                }
            }
            if args.len().is_multiple_of(2) {
                args[args.len() - 1].eval(row, aggregate_values)
            } else {
                Ok(Value::Null)
            }
        }
        ScalarFunc::ToDate => {
            let value = args[0].eval(row, aggregate_values)?;
            if value.is_null() {
                return Ok(Value::Null);
            }
            let Value::Varchar(text) = value else {
                return Err(DbError::TypeMismatch(
                    "TO_DATE requires a string input".into(),
                ));
            };
            let format = if args.len() == 2 {
                match args[1].eval(row, aggregate_values)? {
                    Value::Varchar(format) => Some(format),
                    Value::Null => None,
                    other => {
                        return Err(DbError::TypeMismatch(format!(
                            "TO_DATE format must be a string, got {other:?}"
                        )));
                    }
                }
            } else {
                None
            };
            Ok(Value::Timestamp(parse_timestamp_with_format(
                &text,
                format.as_deref(),
            )?))
        }
        ScalarFunc::Trunc => {
            let value = args[0].eval(row, aggregate_values)?;
            if value.is_null() {
                return Ok(Value::Null);
            }
            // NULL is not omission: TRUNC(x, NULL) is NULL in Oracle for both
            // the numeric digits and the datetime unit (verified against
            // Oracle 23.4), while omitting the argument truncates to the
            // integer/day default.
            let second = if args.len() == 2 {
                match args[1].eval(row, aggregate_values)? {
                    Value::Null => return Ok(Value::Null),
                    other => Some(other),
                }
            } else {
                None
            };
            match value {
                Value::Timestamp(micros) => {
                    let unit = match &second {
                        None => None,
                        Some(Value::Varchar(unit)) => Some(unit.as_str()),
                        Some(other) => {
                            return Err(DbError::TypeMismatch(format!(
                                "TRUNC datetime unit must be a string, got {other:?}"
                            )));
                        }
                    };
                    Ok(Value::Timestamp(crate::datetime::trunc_datetime(
                        micros, unit,
                    )?))
                }
                // TRUNC(number, digits): digits counts fractional digits to
                // keep when positive, positions left of the decimal point
                // when negative; absent digits truncates to an integer.
                // Digit counts are clamped to +-64 after extraction — beyond
                // those magnitudes the outcome no longer changes (positive:
                // no representable value carries that many fractional
                // digits; negative: the result is zero) — so no narrowing
                // cast and no scale multiplication can overflow.
                Value::Decimal(number) => {
                    let digits = trunc_digit_count(&second)?;
                    if digits >= 0 {
                        // No-op fast path: the value already carries at most
                        // `digits` fractional digits. rust_decimal scales
                        // never exceed 28, so large positive counts end here
                        // without arithmetic.
                        if digits >= 28 || number.scale() <= digits as u32 {
                            return Ok(Value::Decimal(number));
                        }
                        return Ok(Value::Decimal(number.round_dp_with_strategy(
                            digits as u32,
                            rust_decimal::RoundingStrategy::ToZero,
                        )));
                    }
                    let magnitude = (-digits) as u32;
                    // 10^29 exceeds every representable decimal magnitude, so
                    // truncation at 29+ integer positions is always zero.
                    if magnitude >= 29 {
                        return Ok(Value::Decimal(rust_decimal::Decimal::ZERO));
                    }
                    let mut scale = rust_decimal::Decimal::ONE;
                    for _ in 0..magnitude {
                        scale *= rust_decimal::Decimal::TEN;
                    }
                    Ok(Value::Decimal((number / scale).trunc() * scale))
                }
                Value::Int64(v) => {
                    let digits = trunc_digit_count(&second)?;
                    if digits >= 0 {
                        return Ok(Value::Int64(v));
                    }
                    let magnitude = (-digits) as u32;
                    // i64 magnitudes stay below 10^19, so truncating at 19+
                    // integer positions is always zero.
                    if magnitude >= 19 {
                        return Ok(Value::Int64(0));
                    }
                    let scale = 10i64.pow(magnitude);
                    // Integer division truncates toward zero, which is
                    // exactly TRUNC's sign-independent behavior:
                    // TRUNC(-123,-2) = -100 in Oracle.
                    Ok(Value::Int64(v / scale * scale))
                }
                Value::Float64(v) => {
                    let digits = trunc_digit_count(&second)?;
                    let factor = 10f64.powi(digits.clamp(-308, 308) as i32);
                    let truncated = if digits >= 0 {
                        // When the scaling multiplication overflows, the
                        // input's magnitude already exceeds the truncation
                        // granularity and the value is its own truncation.
                        let scaled = v * factor;
                        if scaled.is_finite() {
                            scaled.trunc() / factor
                        } else {
                            v
                        }
                    } else {
                        (v / factor).trunc() * factor
                    };
                    Ok(Value::Float64(truncated))
                }
                other => Err(DbError::TypeMismatch(format!(
                    "TRUNC requires a datetime or numeric input, got {other:?}"
                ))),
            }
        }
        ScalarFunc::ToChar => {
            let value = args[0].eval(row, aggregate_values)?;
            if value.is_null() {
                return Ok(Value::Null);
            }
            // Format-model TO_CHAR (`TO_CHAR(x, 'FM…')`) is a large Oracle
            // surface of its own and is rejected honestly for now; the
            // no-format form converts numeric values to their canonical
            // decimal text, matching Oracle's TM9-ish default: trailing
            // zeros stripped, no leading zeros before the decimal point.
            if args.len() == 2 {
                // Oracle: a NULL format model yields a NULL result; a non-NULL
                // format model is the large unimplemented surface.
                match args[1].eval(row, aggregate_values)? {
                    Value::Null => return Ok(Value::Null),
                    _ => {
                        return Err(DbError::Unsupported(
                            "TO_CHAR format models are not implemented".into(),
                        ))
                    }
                }
            }
            let text = match value {
                Value::Int64(n) => n.to_string(),
                Value::Decimal(d) => {
                    let normalized = d.normalize();
                    normalized.to_string()
                }
                Value::Float64(f) => f.to_string(),
                Value::Varchar(s) => s,
                Value::Bool(b) => {
                    return Err(DbError::TypeMismatch(format!(
                        "TO_CHAR does not accept boolean input ({b})"
                    )))
                }
                Value::Timestamp(_) | Value::Bytes(_) => {
                    return Err(DbError::Unsupported(
                        "TO_CHAR for datetime/bytes values is not implemented".into(),
                    ))
                }
                Value::Null => unreachable!("null handled above"),
            };
            Ok(Value::Varchar(text))
        }
    }
}

fn like_match(
    value: &str,
    pattern: &str,
    case_insensitive: bool,
    escape_char: Option<char>,
) -> bool {
    fn inner(value: &[char], pattern: &[char], ci: bool, escape_char: Option<char>) -> bool {
        if pattern.is_empty() {
            return value.is_empty();
        }

        let mut literal = pattern[0];
        let mut consumed = 1;
        let mut escaped = false;
        if Some(literal) == escape_char {
            escaped = true;
            if pattern.len() > 1 {
                literal = pattern[1];
                consumed = 2;
            }
        }

        if !escaped && literal == '%' {
            for skip in 0..=value.len() {
                if inner(&value[skip..], &pattern[consumed..], ci, escape_char) {
                    return true;
                }
            }
            return false;
        }
        if !escaped && literal == '_' {
            return !value.is_empty() && inner(&value[1..], &pattern[consumed..], ci, escape_char);
        }
        if value.is_empty() {
            return false;
        }
        let eq = if ci {
            literal.eq_ignore_ascii_case(&value[0])
        } else {
            literal == value[0]
        };
        eq && inner(&value[1..], &pattern[consumed..], ci, escape_char)
    }
    inner(
        &value.chars().collect::<Vec<_>>(),
        &pattern.chars().collect::<Vec<_>>(),
        case_insensitive,
        escape_char,
    )
}

/// Return direct child expressions in deterministic evaluation order. This is
/// a binder/planner utility; it deliberately includes aggregate arguments so
/// callers can decide whether to cross aggregate boundaries themselves.
/// Rewrite scalar-subquery placeholders into ordinary column references
/// against the evaluation operator's appended slots. Runs once at plan time
/// after probe-planning fixes each slot's output type; any placeholder left
/// after this rewrite is a planner bug, not a runtime state.
/// Shift every column index in a bound subtree by a constant. Used exactly
/// once: PRIOR operands bind against the parent half of the CONNECT BY
/// concatenated evaluation row, whose base is the child half's width. The
/// transform is total over the tree because the operand's column references
/// can only mean parent columns — every other leaf kind carries no row index.
pub fn shift_bound_columns(expr: BoundExpr, shift: usize) -> Result<BoundExpr, DbError> {
    if let BoundExpr::Column { index, data_type } = expr {
        return Ok(BoundExpr::Column {
            index: index + shift,
            data_type,
        });
    }
    crate::planner::map_bound_children_pub(expr, |child| shift_bound_columns(child, shift))
}

/// Demand-driven variant of the scalar-subquery rewrite: placeholders
/// become self-contained `ScalarSubqueryEval` nodes sharing one evaluator,
/// so each subquery runs exactly when a consuming expression demands its
/// value — never for rows or branches that never read it. No row-layout
/// surgery is involved, which is the point: CASE/COALESCE short-circuit
/// semantics (Oracle-verified) fall out of ordinary expression evaluation.
pub fn rewrite_scalar_subqueries_lazy(
    expr: &BoundExpr,
    slot_types: &[DataType],
    evaluator: &std::sync::Arc<crate::executor::ScalarSubqueryEvaluator>,
) -> Result<BoundExpr, DbError> {
    if let BoundExpr::ScalarSubquery { slot, data_type } = expr {
        return Ok(BoundExpr::ScalarSubqueryEval {
            slot: *slot,
            data_type: slot_types.get(*slot).cloned().unwrap_or_else(|| data_type.clone()),
            evaluator: std::sync::Arc::clone(evaluator),
        });
    }
    crate::planner::map_bound_children_pub(expr.clone(), |child| {
        rewrite_scalar_subqueries_lazy(&child, slot_types, evaluator)
    })
}

pub fn child_exprs(expr: &BoundExpr) -> Vec<&BoundExpr> {
    match expr {
        BoundExpr::SequenceRef { .. }
        | BoundExpr::ScalarSubquery { .. }
        | BoundExpr::ScalarSubqueryEval { .. } => vec![],
        BoundExpr::Unary { expr, .. }
        | BoundExpr::IsNull { expr, .. }
        | BoundExpr::IsBool { expr, .. }
        | BoundExpr::Cast { expr, .. } => vec![expr],
        BoundExpr::Binary { left, right, .. } => vec![left, right],
        BoundExpr::Between {
            expr, low, high, ..
        } => vec![expr, low, high],
        BoundExpr::InList { expr, list, .. } => {
            let mut out = Vec::with_capacity(list.len() + 1);
            out.push(expr.as_ref());
            out.extend(list.iter());
            out
        }
        BoundExpr::Like { expr, pattern, .. } => vec![expr, pattern],
        BoundExpr::Scalar { args, .. } => args.iter().collect(),
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => {
            let mut out = Vec::new();
            if let Some(operand) = operand {
                out.push(operand.as_ref());
            }
            for (condition, result) in conditions {
                out.push(condition);
                out.push(result);
            }
            if let Some(else_result) = else_result {
                out.push(else_result.as_ref());
            }
            out
        }
        BoundExpr::Aggregate(spec) => spec.arg.as_deref().into_iter().collect(),
        BoundExpr::Literal(_) | BoundExpr::Column { .. } | BoundExpr::AggregateRef(_) => Vec::new(),
    }
}

pub fn contains_aggregate(expr: &BoundExpr) -> bool {
    match expr {
        BoundExpr::Aggregate(_) => true,
        BoundExpr::Unary { expr, .. }
        | BoundExpr::IsNull { expr, .. }
        | BoundExpr::IsBool { expr, .. }
        | BoundExpr::Cast { expr, .. } => contains_aggregate(expr),
        BoundExpr::Binary { left, right, .. } => {
            contains_aggregate(left) || contains_aggregate(right)
        }
        BoundExpr::Between {
            expr, low, high, ..
        } => contains_aggregate(expr) || contains_aggregate(low) || contains_aggregate(high),
        BoundExpr::InList { expr, list, .. } => {
            contains_aggregate(expr) || list.iter().any(contains_aggregate)
        }
        BoundExpr::Like { expr, pattern, .. } => {
            contains_aggregate(expr) || contains_aggregate(pattern)
        }
        BoundExpr::Scalar { args, .. } => args.iter().any(contains_aggregate),
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => {
            operand
                .as_ref()
                .is_some_and(|expr| contains_aggregate(expr))
                || conditions.iter().any(|(condition, result)| {
                    contains_aggregate(condition) || contains_aggregate(result)
                })
                || else_result
                    .as_ref()
                    .is_some_and(|expr| contains_aggregate(expr))
        }
        _ => false,
    }
}

/// Replace aggregate subtrees with ordinal references while collecting their
/// specs in first-use order.
pub fn collect_aggregates(expr: &BoundExpr, specs: &mut Vec<AggregateSpec>) -> BoundExpr {
    match expr {
        BoundExpr::Aggregate(spec) => {
            let mut spec = spec.clone();
            if let Some(arg) = &spec.arg {
                spec.arg = Some(Box::new(collect_aggregates(arg, specs)));
            }
            specs.push(spec);
            BoundExpr::AggregateRef(specs.len() - 1)
        }
        BoundExpr::Unary { op, expr } => BoundExpr::Unary {
            op: *op,
            expr: Box::new(collect_aggregates(expr, specs)),
        },
        BoundExpr::Binary { left, op, right } => BoundExpr::Binary {
            left: Box::new(collect_aggregates(left, specs)),
            op: op.clone(),
            right: Box::new(collect_aggregates(right, specs)),
        },
        BoundExpr::IsNull { expr, negated } => BoundExpr::IsNull {
            expr: Box::new(collect_aggregates(expr, specs)),
            negated: *negated,
        },
        BoundExpr::IsBool {
            expr,
            value,
            negated,
        } => BoundExpr::IsBool {
            expr: Box::new(collect_aggregates(expr, specs)),
            value: *value,
            negated: *negated,
        },
        BoundExpr::Between {
            expr,
            negated,
            low,
            high,
        } => BoundExpr::Between {
            expr: Box::new(collect_aggregates(expr, specs)),
            negated: *negated,
            low: Box::new(collect_aggregates(low, specs)),
            high: Box::new(collect_aggregates(high, specs)),
        },
        BoundExpr::InList {
            expr,
            list,
            negated,
        } => BoundExpr::InList {
            expr: Box::new(collect_aggregates(expr, specs)),
            list: list
                .iter()
                .map(|item| collect_aggregates(item, specs))
                .collect(),
            negated: *negated,
        },
        BoundExpr::Like {
            expr,
            negated,
            pattern,
            case_insensitive,
            escape_char,
        } => BoundExpr::Like {
            expr: Box::new(collect_aggregates(expr, specs)),
            negated: *negated,
            pattern: Box::new(collect_aggregates(pattern, specs)),
            case_insensitive: *case_insensitive,
            escape_char: *escape_char,
        },
        BoundExpr::Scalar { func, args } => BoundExpr::Scalar {
            func: *func,
            args: args
                .iter()
                .map(|arg| collect_aggregates(arg, specs))
                .collect(),
        },
        BoundExpr::Cast { expr, data_type } => BoundExpr::Cast {
            expr: Box::new(collect_aggregates(expr, specs)),
            data_type: data_type.clone(),
        },
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => BoundExpr::Case {
            operand: operand
                .as_ref()
                .map(|expr| Box::new(collect_aggregates(expr, specs))),
            conditions: conditions
                .iter()
                .map(|(condition, result)| {
                    (
                        collect_aggregates(condition, specs),
                        collect_aggregates(result, specs),
                    )
                })
                .collect(),
            else_result: else_result
                .as_ref()
                .map(|expr| Box::new(collect_aggregates(expr, specs))),
        },
        other => other.clone(),
    }
}

/// True when the expression tree contains any sequence pseudocolumn reference.
pub fn contains_sequence_ref(expr: &BoundExpr) -> bool {
    if matches!(expr, BoundExpr::SequenceRef { .. }) {
        return true;
    }
    child_exprs(expr).into_iter().any(contains_sequence_ref)
}

/// Distinct sequence identities referenced with `NEXTVAL`, in first-use
/// (lexical evaluation) order. Per-row allocation follows this order exactly
/// so duplicate references in one row share a single allocated value (Q2.2).
pub fn nextval_sequences_in_order(exprs: &[BoundExpr]) -> Vec<(Option<u32>, String, String)> {
    fn walk(expr: &BoundExpr, out: &mut Vec<(Option<u32>, String, String)>) {
        if let BoundExpr::SequenceRef {
            sequence_id,
            schema,
            name,
            op,
        } = expr
        {
            if *op == SequenceOp::Next {
                let key = (*sequence_id, schema.clone(), name.clone());
                if !out.contains(&key) {
                    out.push(key);
                }
            }
            return;
        }
        for child in child_exprs(expr) {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    for expr in exprs {
        walk(expr, &mut out);
    }
    out
}

/// Rewrite every sequence reference in the tree to an Int64 literal using
/// first the row-local allocation map, then session CURRVAL state. `currval`
/// is keyed by resolved sequence id; unresolved ids or missing CURRVAL state
/// are structured errors, exactly as Oracle raises ORA-08002. Aggregates are
/// never rewritten across: a reference inside one is a binding-time bug.
pub fn materialize_sequence_refs(
    expr: &BoundExpr,
    row_values: &std::collections::HashMap<u32, i64>,
    currval: &std::collections::HashMap<u32, i64>,
) -> Result<BoundExpr, DbError> {
    let m = |inner: &BoundExpr| materialize_sequence_refs(inner, row_values, currval);
    let b = |inner: &BoundExpr| -> Result<Box<BoundExpr>, DbError> { Ok(Box::new(m(inner)?)) };
    Ok(match expr {
        BoundExpr::ScalarSubquery { .. } => expr.clone(),
        BoundExpr::ScalarSubqueryEval { .. } => expr.clone(),
        BoundExpr::SequenceRef {
            sequence_id,
            schema,
            name,
            op,
        } => {
            let id = sequence_id.ok_or_else(|| {
                DbError::Internal(format!("sequence reference {schema}.{name} never resolved"))
            })?;
            let value = match op {
                SequenceOp::Next => row_values.get(&id).copied().ok_or_else(|| {
                    DbError::Internal(format!(
                        "row-local NEXTVAL allocation missing for sequence {schema}.{name}"
                    ))
                })?,
                SequenceOp::Current => row_values
                    .get(&id)
                    .or_else(|| currval.get(&id))
                    .copied()
                    .ok_or_else(|| {
                        DbError::Constraint(format!(
                            "CURRVAL before NEXTVAL for sequence {schema}.{name}"
                        ))
                    })?,
            };
            BoundExpr::Literal(Value::Int64(value))
        }
        BoundExpr::Literal(_) | BoundExpr::Column { .. } | BoundExpr::AggregateRef(_) => {
            expr.clone()
        }
        BoundExpr::Unary { op, expr: inner } => BoundExpr::Unary {
            op: *op,
            expr: b(inner)?,
        },
        BoundExpr::Binary { left, op, right } => BoundExpr::Binary {
            left: b(left)?,
            op: op.clone(),
            right: b(right)?,
        },
        BoundExpr::IsNull {
            expr: inner,
            negated,
        } => BoundExpr::IsNull {
            expr: b(inner)?,
            negated: *negated,
        },
        BoundExpr::IsBool {
            expr: inner,
            value,
            negated,
        } => BoundExpr::IsBool {
            expr: b(inner)?,
            value: *value,
            negated: *negated,
        },
        BoundExpr::Between {
            expr: inner,
            negated,
            low,
            high,
        } => BoundExpr::Between {
            expr: b(inner)?,
            negated: *negated,
            low: b(low)?,
            high: b(high)?,
        },
        BoundExpr::InList {
            expr: inner,
            list,
            negated,
        } => BoundExpr::InList {
            expr: b(inner)?,
            list: list.iter().map(&m).collect::<Result<Vec<_>, _>>()?,
            negated: *negated,
        },
        BoundExpr::Like {
            expr: inner,
            negated,
            pattern,
            case_insensitive,
            escape_char,
        } => BoundExpr::Like {
            expr: b(inner)?,
            negated: *negated,
            pattern: b(pattern)?,
            case_insensitive: *case_insensitive,
            escape_char: *escape_char,
        },
        BoundExpr::Scalar { func, args } => BoundExpr::Scalar {
            func: *func,
            args: args.iter().map(&m).collect::<Result<Vec<_>, _>>()?,
        },
        BoundExpr::Cast {
            expr: inner,
            data_type,
        } => BoundExpr::Cast {
            expr: b(inner)?,
            data_type: data_type.clone(),
        },
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => BoundExpr::Case {
            operand: operand.as_deref().map(m).transpose()?.map(Box::new),
            conditions: conditions
                .iter()
                .map(|(condition, result)| Ok((m(condition)?, m(result)?)))
                .collect::<Result<Vec<(BoundExpr, BoundExpr)>, DbError>>()?,
            else_result: else_result.as_deref().map(m).transpose()?.map(Box::new),
        },
        BoundExpr::Aggregate(spec) => {
            if spec.arg.as_deref().is_some_and(contains_sequence_ref) {
                return Err(DbError::Internal(
                    "sequence reference reached materialization inside an aggregate".into(),
                ));
            }
            BoundExpr::Aggregate(spec.clone())
        }
    })
}

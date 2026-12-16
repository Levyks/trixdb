//! AST-to-BoundExpr binding, parameter/sequence/subquery capture, and dialect normalization.

use sqlparser::ast::{
    BinaryOperator, CaseWhen, CastKind, CeilFloorKind, DataType as AstDataType, DateTimeField,
    Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Ident, TrimWhereField,
    Value as AstValue,
};
use trixdb_core::{DataType, DbError, Value};

use trixdb_core::Dialect;
use crate::config::LanguageState;
use trixdb_core::datetime::{
    local_micros, now_micros, parse_interval_ds, parse_interval_ym, parse_timestamp,
    parse_timestamp_tz,
};
use crate::ident::normalize_ident;
use trixdb_ir::value::{coerce_value, hex_decode};

use super::ScalarSubqueryCapture;
use trixdb_frontend_support::lower::{LowerHost, SessionValue};
use trixdb_ir::{BinaryOp, Scope, ScopeColumn, UnaryOp};
use trixdb_ir::expr::{
    AggregateFunc, AggregateSpec, BoundExpr, Builtin, ExtractField, FrameBound, ScalarFunc,
    SequenceOp, TrimSide, WindowFrame, WindowFunc, WindowOrderKey, WindowSpec,
    shift_bound_columns, value_to_i64,
};

/// A bind value under the type its caller declared, when the value alone would
/// be read as another type.
pub(crate) fn typed_bind(value: Value, declared: Option<&DataType>) -> BoundExpr {
    let literal = BoundExpr::Literal(value);
    match declared {
        Some(data_type) if literal.data_type() != *data_type => BoundExpr::Cast {
            expr: Box::new(literal),
            data_type: data_type.clone(),
        },
        _ => literal,
    }
}

/// A placeholder compared against something is read as its value alone: the
/// declared type matters for results, and a cast would hide the key from
/// access planning.
fn untype_compared_bind(ast: &Expr, bound: &mut BoundExpr) {
    let mut ast = ast;
    while let Expr::Nested(inner) = ast {
        ast = inner;
    }
    if !matches!(ast, Expr::Value(value) if matches!(value.value, AstValue::Placeholder(_))) {
        return;
    }
    match bound {
        BoundExpr::Cast { expr, .. } if matches!(**expr, BoundExpr::Literal(_)) => {
            let value = std::mem::replace(&mut **expr, BoundExpr::Literal(Value::Null));
            *bound = value;
        }
        BoundExpr::BindSlot { data_type, .. } => {
            *data_type = DataType::Varchar { max_len: None };
        }
        _ => {}
    }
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

fn bind_extract_field(field: &DateTimeField) -> Result<ExtractField, DbError> {
    match field {
        DateTimeField::Year | DateTimeField::Years => Ok(ExtractField::Year),
        DateTimeField::Month | DateTimeField::Months => Ok(ExtractField::Month),
        DateTimeField::Day | DateTimeField::Days => Ok(ExtractField::Day),
        DateTimeField::Hour | DateTimeField::Hours => Ok(ExtractField::Hour),
        DateTimeField::Minute | DateTimeField::Minutes => Ok(ExtractField::Minute),
        DateTimeField::Second | DateTimeField::Seconds => Ok(ExtractField::Second),
        DateTimeField::Quarter => Ok(ExtractField::Quarter),
        DateTimeField::DayOfWeek | DateTimeField::Dow => Ok(ExtractField::DayOfWeek),
        DateTimeField::DayOfYear | DateTimeField::Doy => Ok(ExtractField::DayOfYear),
        DateTimeField::Microsecond | DateTimeField::Microseconds => Ok(ExtractField::Microsecond),
        DateTimeField::Epoch => Ok(ExtractField::Epoch),
        other => Err(DbError::Unsupported(format!(
            "unsupported EXTRACT field `{other}`"
        ))),
    }
}

/// Put a literal compared with `side` into the stored spelling: UUID case, ENUM
/// member spelling, two-digit YEAR, and MySQL booleans against integers. The
/// column's domain was resolved when it was defined; nothing is re-derived
/// here, and no value is padded, narrowed or range-checked, because a
/// comparison reads the literal as written.
pub(crate) fn normalize_literal(side: &BoundExpr, literal: &mut BoundExpr) {
    let data_type = side.data_type();
    if let BoundExpr::Column { declared, .. } = side
        && !declared.is_empty()
        && let BoundExpr::Literal(value) = literal
    {
        if let Value::Bool(flag) = *value
            && matches!(data_type, DataType::Int64 | DataType::Unsigned { .. })
        {
            *value = Value::Int64(i64::from(flag));
        }
        if declared.starts_with("year")
            && let Ok(domain) = trixdb_core::Domain::year(1901, 2155, true)
            && let Ok(stored) = domain.normalize_input("", value.clone())
        {
            *value = stored;
        }
    }
    if matches!(data_type, DataType::Uuid | DataType::Enum { .. })
        && let BoundExpr::Literal(value @ Value::Varchar(_)) = literal
        && let Ok(stored) = trixdb_ir::value::coerce_value(value.clone(), &data_type)
    {
        *value = stored;
    }
}

#[derive(Clone)]
pub struct Binder<'a> {
    binds: &'a [Value],
    config: &'a LanguageState,
    /// Lexical slot assignment fixed at parse time. The binder never
    /// allocates positions: every placeholder already carries an internal
    /// occurrence id, and this map is the only way to resolve it.
    layout: &'a trixdb_frontend_support::bind::BindLayout,
    /// Scalar subqueries captured during binding, in slot order. The planner
    /// drains this table after binding projection expressions.
    pub scalar_subqueries: Vec<ScalarSubqueryCapture>,
    /// Analytic calls captured while binding a select list, with the row
    /// position of the first appended window column. `None` rejects them.
    pub windows: Option<(usize, Vec<WindowSpec>)>,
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
    /// `ORDER SIBLINGS BY` keys, taken by the CONNECT BY of the query block.
    pub(crate) sibling_order: Option<Vec<sqlparser::ast::OrderByExpr>>,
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
    /// When true, placeholders compile to `BoundExpr::BindSlot` instead of
    /// reading `self.binds`, allowing bind-independent `LogicalQuery` templates.
    pub defer_binds: bool,
    /// When true, `USER` / `UID` / `LAST_INSERT_ID` / session zone compile to
    /// runtime slots resolved once from the statement frame, not literals.
    pub capture_bind_slots: bool,
    /// With `capture_bind_slots`, also keeps MySQL `CURDATE()` and `USER()`
    /// free of bind-time values, and leaves variable reads to the caller's
    /// cache key, so a column default stays reusable.
    pub(crate) slot_definition_values: bool,
    /// Set if binding observed constructs whose structure depends on the
    /// execution moment or bind value types (statement clock, temporal `+/-` bind).
    pub template_uncacheable: bool,
}

impl<'a> Binder<'a> {
    pub fn new(
        binds: &'a [Value],
        config: &'a LanguageState,
        layout: &'a trixdb_frontend_support::bind::BindLayout,
    ) -> Self {
        Self {
            allow_sequence_refs: false,
            binds,
            config,
            layout,
            scalar_subqueries: Vec::new(),
            windows: None,
            allow_scalar_subqueries: false,
            prior_scope: None,
            sibling_order: None,
            outer_scope: None,
            outer_values: None,
            used_outer: false,
            statement_instant: now_micros(),
            defer_binds: false,
            capture_bind_slots: false,
            slot_definition_values: false,
            template_uncacheable: false,
        }
    }

    pub(crate) fn layout(&self) -> &trixdb_frontend_support::bind::BindLayout {
        self.layout
    }

    pub fn dialect(&self) -> Dialect {
        self.config.dialect
    }

    /// The statement clock reading substituted for NOW()/SYSDATE/
    /// SYSTIMESTAMP: one stable UTC instant shared by every occurrence and
    /// every row of the executing statement (D3.3).
    fn statement_timestamp(&mut self) -> BoundExpr {
        if self.capture_bind_slots {
            return BoundExpr::RuntimeSlot {
                slot: trixdb_ir::RuntimeSlot::ClockMicros,
                data_type: DataType::timestamp(),
            };
        }
        self.template_uncacheable = true;
        BoundExpr::Literal(Value::Timestamp(self.statement_instant))
    }

    /// Oracle describes `DATE` literals, `SYSDATE` and `CURRENT_DATE` as
    /// `DATE`, not `TIMESTAMP`; the value representation is shared.
    fn oracle_date(&self, expr: BoundExpr, is_date: bool) -> BoundExpr {
        if is_date && self.config.semantics().date_values_are_date {
            BoundExpr::Cast {
                expr: Box::new(expr),
                data_type: DataType::Date,
            }
        } else {
            expr
        }
    }

    /// The statement clock with a zone: the session zone's offset at that
    /// instant (`CURRENT_TIMESTAMP`), or UTC (`SYSTIMESTAMP`).
    fn zoned_timestamp(&mut self, session_zone: bool) -> BoundExpr {
        if self.capture_bind_slots {
            return BoundExpr::RuntimeSlot {
                slot: if session_zone {
                    trixdb_ir::RuntimeSlot::ClockSessionZoned
                } else {
                    trixdb_ir::RuntimeSlot::ClockUtcZoned
                },
                data_type: DataType::TimestampTz {
                    precision: trixdb_core::DEFAULT_TIMESTAMP_PRECISION,
                },
            };
        }
        self.template_uncacheable = true;
        BoundExpr::Literal(Value::TimestampTz {
            utc_micros: self.statement_instant,
            offset_minutes: if session_zone {
                self.config.offset_at(self.statement_instant)
            } else {
                0
            },
        })
    }

    pub fn bind(&mut self, expr: &Expr, scope: &Scope) -> Result<BoundExpr, DbError> {
        // Vendor forms belong to the frontend; what it leaves is shared.
        let frontend = self.config.frontend();
        if let Some(bound) = frontend.lower_expression(self, expr, scope)? {
            return Ok(bound);
        }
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
                    list: false,
                    compiled: Default::default(),
                });
                // Type is refined by the planner's probe-plan rewrite before
                // any consumer can observe it.
                Ok(BoundExpr::ScalarSubquery {
                    slot,
                    data_type: DataType::Varchar { max_len: None },
                })
            }
            Expr::InSubquery {
                expr,
                subquery,
                negated,
            } => {
                if !self.allow_scalar_subqueries {
                    return Err(DbError::Unsupported(
                        "IN subqueries are only supported in projection and WHERE positions"
                            .into(),
                    ));
                }
                if matches!(expr.as_ref(), Expr::Tuple(_)) {
                    return Err(DbError::Unsupported(
                        "multi-column IN subqueries are not supported".into(),
                    ));
                }
                let needle = self.bind(expr, scope)?;
                let slot = self.scalar_subqueries.len();
                self.scalar_subqueries.push(ScalarSubqueryCapture {
                    query: subquery.clone(),
                    outer_scope: scope.clone(),
                    first_row_only: false,
                    list: true,
                    compiled: Default::default(),
                });
                Ok(BoundExpr::InSubquery {
                    expr: Box::new(needle),
                    list: Box::new(BoundExpr::ScalarSubquery {
                        slot,
                        data_type: DataType::Varchar { max_len: None },
                    }),
                    negated: *negated,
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
                let flat_projection = select.distinct.is_none()
                    && select.having.is_none()
                    && matches!(
                        &select.group_by,
                        sqlparser::ast::GroupByExpr::Expressions(exprs, _) if exprs.is_empty()
                    )
                    && select.projection.iter().all(|item| match item {
                        sqlparser::ast::SelectItem::UnnamedExpr(expr)
                        | sqlparser::ast::SelectItem::ExprWithAlias { expr, .. } => {
                            !ast_contains_function_call(expr)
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
                    list: false,
                    compiled: Default::default(),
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
                    AstDataType::Date | AstDataType::TimestampNtz(_) => {
                        let literal = BoundExpr::Literal(Value::Timestamp(parse_timestamp(&raw)?));
                        Ok(self.oracle_date(
                            literal,
                            matches!(typed.data_type, AstDataType::Date),
                        ))
                    }
                    // A literal carrying an offset is zone-aware.
                    AstDataType::Timestamp(_, _) => {
                        let (utc_micros, offset_minutes) = parse_timestamp_tz(&raw)?;
                        let zoned = utc_micros != local_micros(utc_micros, offset_minutes)
                            || parse_timestamp(raw.trim()).is_err();
                        Ok(BoundExpr::Literal(if zoned {
                            Value::TimestampTz {
                                utc_micros,
                                offset_minutes,
                            }
                        } else {
                            Value::Timestamp(utc_micros)
                        }))
                    }
                    _ => {
                        let target = crate::dialect::Frontend::for_dialect(self.config.dialect).data_type(&typed.data_type)?;
                        let coerced = coerce_value(self.normalize_string(raw), &target)?;
                        Ok(BoundExpr::Literal(coerced))
                    }
                }
            }
            Expr::Interval(interval) => interval_literal(interval).map(BoundExpr::Literal),
            Expr::UnaryOp { op, expr } => Ok(BoundExpr::Unary {
                op: ir_unary_op(op)?,
                expr: Box::new(self.bind(expr, scope)?),
            }),
            Expr::IsUnknown(inner) => Ok(BoundExpr::IsNull {
                expr: Box::new(self.bind(inner, scope)?),
                negated: false,
            }),
            Expr::IsNotUnknown(inner) => Ok(BoundExpr::IsNull {
                expr: Box::new(self.bind(inner, scope)?),
                negated: true,
            }),
            Expr::BinaryOp { left, op, right } => {
                let bound_left = self.bind(left, scope)?;
                let bound_right = self.bind(right, scope)?;
                let (mut bound_left, mut bound_right) = match frontend.temporal_arithmetic(
                    (left, right),
                    op,
                    bound_left,
                    bound_right,
                ) {
                    Ok(lowered) => return Ok(lowered),
                    Err(operands) => operands,
                };
                let open = |side: &BoundExpr| {
                    matches!(side, BoundExpr::BindSlot { .. } | BoundExpr::Outer { .. })
                };
                if self.defer_binds
                    && (open(&bound_left) || open(&bound_right))
                    && matches!(op, BinaryOperator::Plus | BinaryOperator::Minus)
                    && (bound_left.data_type().is_temporal()
                        || bound_right.data_type().is_temporal()
                        // Two parameters may both be dates, which only their
                        // values tell.
                        || (open(&bound_left) && open(&bound_right)))
                {
                    self.template_uncacheable = true;
                }
                if matches!(
                    op,
                    BinaryOperator::Eq
                        | BinaryOperator::NotEq
                        | BinaryOperator::Lt
                        | BinaryOperator::LtEq
                        | BinaryOperator::Gt
                        | BinaryOperator::GtEq
                ) {
                    untype_compared_bind(left, &mut bound_left);
                    untype_compared_bind(right, &mut bound_right);
                    normalize_literal(&bound_left, &mut bound_right);
                    normalize_literal(&bound_right, &mut bound_left);
                }
                Ok(BoundExpr::Binary {
                    left: Box::new(bound_left),
                    op: ir_binary_op(op)?,
                    right: Box::new(bound_right),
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
            } => {
                let probe = self.bind(inner, scope)?;
                let mut lower = self.bind(low, scope)?;
                let mut upper = self.bind(high, scope)?;
                untype_compared_bind(low, &mut lower);
                untype_compared_bind(high, &mut upper);
                Ok(BoundExpr::Between {
                    expr: Box::new(probe),
                    negated: *negated,
                    low: Box::new(lower),
                    high: Box::new(upper),
                })
            }
            Expr::InList {
                expr: inner,
                list,
                negated,
            } => {
                let probe = self.bind(inner, scope)?;
                let mut items = list
                    .iter()
                    .map(|item| self.bind(item, scope))
                    .collect::<Result<Vec<_>, _>>()?;
                for (ast, item) in list.iter().zip(&mut items) {
                    untype_compared_bind(ast, item);
                    normalize_literal(&probe, item);
                }
                Ok(BoundExpr::InList {
                    expr: Box::new(probe),
                    list: items,
                    negated: *negated,
                })
            }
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
                    data_type: crate::dialect::Frontend::for_dialect(self.config.dialect).data_type(data_type)?,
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
            Expr::Trim {
                trim_where,
                trim_what,
                expr: inner,
                trim_characters,
            } => {
                let side = match trim_where {
                    Some(TrimWhereField::Leading) => TrimSide::Leading,
                    Some(TrimWhereField::Trailing) => TrimSide::Trailing,
                    Some(TrimWhereField::Both) | None => TrimSide::Both,
                };
                let mut args = vec![self.bind(inner, scope)?];
                if let Some(what) = trim_what {
                    args.push(self.bind(what, scope)?);
                } else if let Some(chars) = trim_characters
                    && !chars.is_empty()
                {
                    if chars.len() == 1 {
                        args.push(self.bind(&chars[0], scope)?);
                    } else {
                        return Err(DbError::Unsupported(
                            "TRIM with multiple character arguments is not supported".into(),
                        ));
                    }
                }
                Ok(BoundExpr::Scalar {
                    func: ScalarFunc::Trim(side),
                    args,
                })
            }
            Expr::Position { expr: needle, r#in } => Ok(BoundExpr::Scalar {
                func: ScalarFunc::Instr,
                args: vec![self.bind(r#in, scope)?, self.bind(needle, scope)?],
            }),
            Expr::Extract { field, expr, .. } => {
                let extract_field = bind_extract_field(field)?;
                Ok(BoundExpr::Scalar {
                    func: ScalarFunc::Extract(extract_field),
                    args: vec![self.bind(expr, scope)?],
                })
            }
            Expr::Ceil { expr, field } => {
                if !matches!(field, CeilFloorKind::DateTimeField(DateTimeField::NoDateTime)) {
                    return Err(DbError::Unsupported(
                        "CEIL with datetime field or scale is not supported".into(),
                    ));
                }
                Ok(BoundExpr::Scalar {
                    func: ScalarFunc::Ceil,
                    args: vec![self.bind(expr, scope)?],
                })
            }
            Expr::Floor { expr, field } => {
                if !matches!(field, CeilFloorKind::DateTimeField(DateTimeField::NoDateTime)) {
                    return Err(DbError::Unsupported(
                        "FLOOR with datetime field or scale is not supported".into(),
                    ));
                }
                Ok(BoundExpr::Scalar {
                    func: ScalarFunc::Floor,
                    args: vec![self.bind(expr, scope)?],
                })
            }
            other => Err(DbError::Unsupported(format!(
                "unsupported expression `{other}`"
            ))),
        }
    }

    /// A column of an input row as the session reads it: a `WITH LOCAL TIME
    /// ZONE` instant is shown in the session zone.
    pub(crate) fn column_read(&self, index: usize, column: &ScopeColumn) -> BoundExpr {
        let column = BoundExpr::Column {
            index,
            data_type: column.data_type.clone(),
            declared: column.declared.clone(),
        };
        let minutes = self.config.time_zone_minutes;
        match column.data_type() {
            DataType::TimestampLtz { .. } if minutes != 0 => BoundExpr::Scalar {
                func: ScalarFunc::LocalTimestamp(minutes),
                args: vec![column],
            },
            _ => column,
        }
    }

    fn last_insert_id(&self) -> BoundExpr {
        if self.capture_bind_slots {
            BoundExpr::RuntimeSlot {
                slot: trixdb_ir::RuntimeSlot::LastInsertId,
                data_type: DataType::Int64,
            }
        } else {
            BoundExpr::Literal(Value::Int64(
                i64::try_from(self.config.last_insert_id).unwrap_or(i64::MAX),
            ))
        }
    }

    fn previous_row_count(&self) -> BoundExpr {
        if self.capture_bind_slots {
            BoundExpr::RuntimeSlot {
                slot: trixdb_ir::RuntimeSlot::PreviousRowCount,
                data_type: DataType::Int64,
            }
        } else {
            BoundExpr::Literal(Value::Int64(self.config.row_count))
        }
    }

    fn bind_identifier(&mut self, ident: &Ident, scope: &Scope) -> Result<BoundExpr, DbError> {
        let name = normalize_ident(ident, self.config.dialect);
        if ident.quote_style.is_none() {
            let frontend = self.config.frontend();
            if let Some(bound) = frontend.lower_identifier(self, &name, scope)? {
                return Ok(bound);
            }
        }
        let index = match scope.resolve(None, &name) {
            Ok(index) => index,
            // An unqualified name the subquery's own tables lack falls to the
            // enclosing query, as in Oracle.
            Err(DbError::ColumnNotFound(missing)) => {
                return match self.resolve_outer(None, &name)? {
                    Some(bound) => Ok(bound),
                    None => Err(DbError::ColumnNotFound(missing)),
                };
            }
            Err(other) => return Err(other),
        };
        Ok(self.column_read(index, &scope.columns[index]))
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
        // A program template records the correlation; its values arrive when
        // the program is opened for an outer row.
        if self.capture_bind_slots && self.outer_values.is_none() {
            return Ok(Some(BoundExpr::Outer {
                index,
                data_type: outer.columns[index].data_type.clone(),
            }));
        }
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
        if !self.config.semantics().sequences {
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
            Ok(index) => Ok(self.column_read(index, &scope.columns[index])),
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
                        Value::Decimal(trixdb_core::numeric::parse_exact_decimal(text)?)
                    }
                } else {
                    // Exact conversion only: plain parsing rounds input with
                    // too many significant digits, which can silently make
                    // unequal literals compare equal — including in keys and
                    // index bounds (finding D). Scientific notation is
                    // normalized by exact decimal-point movement, never by
                    // arithmetic that could round.
                    Value::Decimal(trixdb_core::numeric::parse_exact_decimal(text)?)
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
            AstValue::Placeholder(text) => {
                if self.defer_binds {
                    return self.bind_placeholder_slot(text);
                }
                let value = self.bind_value_for_placeholder(text)?;
                let declared = trixdb_frontend_support::bind::BindLayout::decode_internal(text)
                    .and_then(|id| self.layout.occurrence(id))
                    .and_then(|occurrence| self.layout.declared_type(occurrence.slot as usize));
                return Ok(typed_bind(value, declared));
            }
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

    fn bind_placeholder_slot(&self, text: &str) -> Result<BoundExpr, DbError> {
        let id = trixdb_frontend_support::bind::BindLayout::decode_internal(text).ok_or_else(|| {
            DbError::Internal(format!(
                "placeholder `{text}` was not assigned a lexical occurrence at parse time"
            ))
        })?;
        let occurrence = self.layout.occurrence(id).ok_or_else(|| {
            DbError::Internal(format!("unknown bind occurrence id {id} in this statement"))
        })?;
        let index = occurrence.slot as usize;
        let data_type = self
            .layout
            .declared_type(index)
            .cloned()
            .unwrap_or(DataType::Varchar { max_len: None });
        Ok(BoundExpr::BindSlot { index, data_type })
    }

    fn bind_value_for_placeholder(&mut self, text: &str) -> Result<Value, DbError> {
        let id = trixdb_frontend_support::bind::BindLayout::decode_internal(text).ok_or_else(|| {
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
                trixdb_frontend_support::bind::BindLabel::Numbered(number) => format!(":{number}"),
                trixdb_frontend_support::bind::BindLabel::Named { spelling, .. } => spelling.clone(),
                trixdb_frontend_support::bind::BindLabel::Anonymous => "?".to_string(),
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

    /// `wrap_connect_by` adds a hidden column named by each path expression.
    fn hierarchy_column(&self, expr: &Expr, scope: &Scope) -> Result<BoundExpr, DbError> {
        let index = scope.resolve(None, &expr.to_string()).map_err(|_| DbError::Rule(trixdb_core::Rule::HierarchyFunctionWithoutConnectBy))?;
        Ok(BoundExpr::Column {
            index,
            data_type: scope.columns[index].data_type.clone(),
            declared: scope.columns[index].declared.clone(),
        })
    }

    fn is_ordered_aggregate(&self, name: &str) -> bool {
        self.config.frontend().is_ordered_aggregate(name)
    }

    fn bind_ordered_aggregate(
        &mut self,
        function: &sqlparser::ast::Function,
        name: &str,
        scope: &Scope,
    ) -> Result<AggregateSpec, DbError> {
        let frontend = self.config.frontend();
        frontend.lower_ordered_aggregate(self, function, name, scope)
    }

    /// Bind `f(args) OVER (...)`: the call is recorded and replaced by the
    /// column the window operator appends for it.
    fn bind_window(
        &mut self,
        function: &sqlparser::ast::Function,
        name: &str,
        over: &sqlparser::ast::WindowType,
        scope: &Scope,
    ) -> Result<BoundExpr, DbError> {
        use sqlparser::ast::{WindowFrameBound, WindowFrameUnits, WindowType};

        let Some((base, mut windows)) = self.windows.take() else {
            return Err(DbError::Rule(trixdb_core::Rule::WindowNotAllowed));
        };
        let WindowType::WindowSpec(spec) = over else {
            return Err(DbError::Unsupported("named windows are not supported".into()));
        };
        if function.null_treatment.is_some()
            || function.filter.is_some()
            || spec.window_name.is_some()
        {
            return Err(DbError::Unsupported(format!(
                "{name} OVER with NULL treatment, FILTER or a named window is not supported"
            )));
        }
        let distinct = matches!(
            &function.args,
            FunctionArguments::List(list)
                if matches!(list.duplicate_treatment, Some(sqlparser::ast::DuplicateTreatment::Distinct))
        );
        // Windows do not nest: `self.windows` stays taken while the operands
        // bind, so an inner OVER fails above.
        let wildcard = function_arg_is_wildcard(function);
        let ordered = self
            .is_ordered_aggregate(name)
            .then(|| self.bind_ordered_aggregate(function, name, scope))
            .transpose()?;
        let mut args = match ordered {
            Some(_) => Vec::new(),
            None => self.arguments(function, scope)?,
        };
        if wildcard {
            args.clear();
        }
        let partition = spec
            .partition_by
            .iter()
            .map(|e| self.bind(e, scope))
            .collect::<Result<Vec<_>, _>>()?;
        let order = spec
            .order_by
            .iter()
            .map(|key| {
                let desc = key.options.asc == Some(false);
                Ok(WindowOrderKey {
                    expr: self.bind(&key.expr, scope)?,
                    desc,
                    nulls_first: key
                        .options
                        .nulls_first
                        .unwrap_or_else(|| self.config.semantics().nulls_first(desc)),
                })
            })
            .collect::<Result<Vec<_>, DbError>>()?;

        let invalid = |message: &str| DbError::Rule(trixdb_core::Rule::WindowFrame(message.to_string()));
        let frame = match &spec.window_frame {
            None => None,
            Some(_) if order.is_empty() => return Err(invalid("a window frame requires ORDER BY")),
            Some(frame) => {
                let rows = match frame.units {
                    WindowFrameUnits::Rows => true,
                    WindowFrameUnits::Range => false,
                    WindowFrameUnits::Groups => {
                        return Err(DbError::Unsupported("GROUPS frames are not supported".into()));
                    }
                };
                let mut bound = |b: &WindowFrameBound| -> Result<FrameBound, DbError> {
                    let mut count = |e: &Expr| -> Result<u64, DbError> {
                        if !rows {
                            return Err(DbError::Unsupported(
                                "RANGE frames with offsets are not supported".into(),
                            ));
                        }
                        let value = self
                            .bind(e, &Scope::default())?
                            .eval(&trixdb_core::Row::new(Vec::new()))?;
                        u64::try_from(value_to_i64(&value, "window frame")?)
                            .map_err(|_| invalid("frame offset must not be negative"))
                    };
                    Ok(match b {
                        WindowFrameBound::CurrentRow => FrameBound::CurrentRow,
                        WindowFrameBound::Preceding(None) => FrameBound::UnboundedPreceding,
                        WindowFrameBound::Following(None) => FrameBound::UnboundedFollowing,
                        WindowFrameBound::Preceding(Some(e)) => FrameBound::Preceding(count(e)?),
                        WindowFrameBound::Following(Some(e)) => FrameBound::Following(count(e)?),
                    })
                };
                let start = bound(&frame.start_bound)?;
                let end = match &frame.end_bound {
                    Some(end) => bound(end)?,
                    None => FrameBound::CurrentRow,
                };
                Some(WindowFrame { rows, start, end })
            }
        };

        if let Some(aggregate) = ordered {
            if !order.is_empty() || frame.is_some() {
                return Err(invalid("ORDER BY is not allowed in this OVER clause"));
            }
            let data_type = BoundExpr::Aggregate(aggregate.clone()).data_type();
            let index = base + windows.len();
            windows.push(WindowSpec {
                func: WindowFunc::Aggregate(Box::new(aggregate)),
                args: Vec::new(),
                partition,
                order,
                frame,
                data_type: data_type.clone(),
            });
            self.windows = Some((base, windows));
            return Ok(BoundExpr::Column {
                index,
                data_type,
                declared: String::new(),
            });
        }
        let aggregate = match name {
            "COUNT" => Some(AggregateFunc::Count),
            "SUM" => Some(AggregateFunc::Sum),
            "MIN" => Some(AggregateFunc::Min),
            "MAX" => Some(AggregateFunc::Max),
            "AVG" => Some(AggregateFunc::Avg),
            _ => None,
        };
        let arity = |min: usize, max: usize| -> Result<(), DbError> {
            if (min..=max).contains(&args.len()) {
                Ok(())
            } else {
                Err(DbError::Rule(trixdb_core::Rule::FunctionArgumentCount(name.to_string())))
            }
        };
        let needs_order = || -> Result<(), DbError> {
            if order.is_empty() {
                Err(DbError::Rule(trixdb_core::Rule::WindowRequiresOrder(name.to_string())))
            } else {
                Ok(())
            }
        };
        let (func, data_type) = if let Some(func) = aggregate {
            arity(usize::from(!wildcard), 1)?;
            let aggregate = AggregateSpec {
                func,
                arg: args.first().cloned().map(Box::new),
                distinct,
                ordered: None,
            };
            let data_type = BoundExpr::Aggregate(aggregate.clone()).data_type();
            (WindowFunc::Aggregate(Box::new(aggregate)), data_type)
        } else {
            let first = || args.first().map_or(DataType::Int64, BoundExpr::data_type);
            let (func, data_type) = match name {
                "ROW_NUMBER" => (WindowFunc::RowNumber, DataType::Int64),
                "RANK" => (WindowFunc::Rank, DataType::Int64),
                "DENSE_RANK" => (WindowFunc::DenseRank, DataType::Int64),
                "PERCENT_RANK" => (WindowFunc::PercentRank, DataType::Float64),
                "CUME_DIST" => (WindowFunc::CumeDist, DataType::Float64),
                "NTILE" => (WindowFunc::Ntile, DataType::Int64),
                "LAG" => (WindowFunc::Lag, first()),
                "LEAD" => (WindowFunc::Lead, first()),
                "FIRST_VALUE" => (WindowFunc::FirstValue, first()),
                "LAST_VALUE" => (WindowFunc::LastValue, first()),
                "NTH_VALUE" => (WindowFunc::NthValue, first()),
                "RATIO_TO_REPORT" => (WindowFunc::RatioToReport, DataType::Float64),
                _ => {
                    return Err(DbError::Unsupported(format!(
                        "window function `{name}` is not supported"
                    )));
                }
            };
            match func {
                WindowFunc::RowNumber
                | WindowFunc::Rank
                | WindowFunc::DenseRank
                | WindowFunc::PercentRank
                | WindowFunc::CumeDist => {
                    arity(0, 0)?;
                    needs_order()?;
                }
                WindowFunc::Ntile => {
                    arity(1, 1)?;
                    needs_order()?;
                }
                WindowFunc::Lag | WindowFunc::Lead => {
                    arity(1, 3)?;
                    needs_order()?;
                }
                WindowFunc::NthValue => arity(2, 2)?,
                _ => arity(1, 1)?,
            }
            (func, data_type)
        };
        let index = base + windows.len();
        windows.push(WindowSpec {
            func,
            args,
            partition,
            order,
            frame,
            data_type: data_type.clone(),
        });
        self.windows = Some((base, windows));
        Ok(BoundExpr::Column {
            index,
            data_type,
            declared: String::new(),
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
        if let Some(over) = &function.over {
            return self.bind_window(function, &name, over, scope);
        }

        if matches!(name.as_str(), "COUNT" | "SUM" | "MIN" | "MAX" | "AVG") {
            let func = match name.as_str() {
                "COUNT" => AggregateFunc::Count,
                "SUM" => AggregateFunc::Sum,
                "MIN" => AggregateFunc::Min,
                "MAX" => AggregateFunc::Max,
                _ => AggregateFunc::Avg,
            };
            let mut args = self.arguments(function, scope)?;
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
                ordered: None,
            }));
        }

        if self.is_ordered_aggregate(&name) {
            return Ok(BoundExpr::Aggregate(
                self.bind_ordered_aggregate(function, &name, scope)?,
            ));
        }

        let mut args = self.arguments(function, scope)?;
        let frontend = self.config.frontend();
        frontend.default_arguments(self, &name, &mut args);
        let Some(def) = frontend.builtin(&name) else {
            return Err(DbError::Unsupported(format!(
                "unsupported scalar function `{name}`"
            )));
        };
        if !def.signature().accepts_count(args.len()) {
            return Err(DbError::TypeMismatch(format!(
                "wrong number of arguments to `{name}`"
            )));
        }
        match def.kind {
            Builtin::StatementTimestamp => Ok(self.statement_timestamp()),
            Builtin::Scalar(func) => Ok(BoundExpr::Scalar { func, args }),
            Builtin::Nvl2 => {
                let mut iter = args.into_iter();
                let target = iter.next().expect("arity checked");
                let if_not_null = iter.next().expect("arity checked");
                let if_null = iter.next().expect("arity checked");
                Ok(BoundExpr::Case {
                    operand: None,
                    conditions: vec![(
                        BoundExpr::IsNull {
                            expr: Box::new(target),
                            negated: true,
                        },
                        if_not_null,
                    )],
                    else_result: Some(Box::new(if_null)),
                })
            }
            Builtin::If => {
                let mut iter = args.into_iter();
                let cond = iter.next().expect("arity checked");
                let then_expr = iter.next().expect("arity checked");
                let else_expr = iter.next().expect("arity checked");
                Ok(BoundExpr::Case {
                    operand: None,
                    conditions: vec![(cond, then_expr)],
                    else_result: Some(Box::new(else_expr)),
                })
            }
        }
    }

}

impl LowerHost for Binder<'_> {
    fn bind(&mut self, expr: &Expr, scope: &Scope) -> Result<BoundExpr, DbError> {
        Binder::bind(self, expr, scope)
    }

    fn session_value(&mut self, value: SessionValue) -> BoundExpr {
        use trixdb_ir::RuntimeSlot;
        let text = DataType::Varchar { max_len: None };
        let slot = |slot, data_type| BoundExpr::RuntimeSlot { slot, data_type };
        let literal = |text: String| BoundExpr::Literal(Value::Varchar(text));
        match value {
            SessionValue::Clock => self.statement_timestamp(),
            SessionValue::UtcZonedClock => self.zoned_timestamp(false),
            SessionValue::SessionZonedClock => self.zoned_timestamp(true),
            SessionValue::LastInsertId => self.last_insert_id(),
            SessionValue::RowCount => self.previous_row_count(),
            SessionValue::UserName if self.capture_bind_slots => slot(RuntimeSlot::User, text),
            SessionValue::UserName => literal(self.config.user.clone()),
            SessionValue::UserId if self.capture_bind_slots => {
                slot(RuntimeSlot::UserId, DataType::Int64)
            }
            SessionValue::UserId => BoundExpr::Literal(Value::Int64(
                i64::try_from(self.config.user_id).unwrap_or(i64::MAX),
            )),
            SessionValue::CurrentSchema if self.capture_bind_slots => {
                slot(RuntimeSlot::CurrentSchema, text)
            }
            SessionValue::CurrentSchema => literal(self.config.schema.clone()),
            SessionValue::TimeZone if self.capture_bind_slots => {
                slot(RuntimeSlot::SessionTimeZone, text)
            }
            SessionValue::TimeZone => literal(match &self.config.time_zone_region {
                Some(region) => region.clone(),
                None => {
                    let minutes = self.config.time_zone_minutes;
                    let sign = if minutes < 0 { '-' } else { '+' };
                    let minutes = minutes.unsigned_abs();
                    format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
                }
            }),
        }
    }

    fn user_name(&self) -> &str {
        &self.config.user
    }

    fn schema_name(&self) -> &str {
        &self.config.schema
    }

    fn defining(&self) -> bool {
        self.slot_definition_values
    }

    fn baked_instant(&mut self) -> i64 {
        self.template_uncacheable = true;
        self.statement_instant
    }

    fn mark_unreusable(&mut self) {
        self.template_uncacheable = true;
    }

    fn variable(&mut self, name: &str, system: bool) -> Result<BoundExpr, DbError> {
        // The session's value is read now, so the plan is not reusable; a
        // column default keys its cache by the value instead.
        self.template_uncacheable |= !self.slot_definition_values;
        Ok(BoundExpr::Literal(if system {
            self.config.system_variable(name)?
        } else {
            self.config.user_variable(name)
        }))
    }

    fn hierarchy_column(&self, written: &Expr, scope: &Scope) -> Result<BoundExpr, DbError> {
        Binder::hierarchy_column(self, written, scope)
    }

    fn date_format(&self) -> Option<&str> {
        self.config.date_format.as_deref()
    }

    fn timestamp_format(&self) -> Option<&str> {
        self.config.timestamp_format.as_deref()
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

/// `INTERVAL '…' <field> [TO <field>]`.
fn interval_literal(interval: &sqlparser::ast::Interval) -> Result<Value, DbError> {
    use sqlparser::ast::DateTimeField as Field;
    let text = match interval.value.as_ref() {
        Expr::Value(value) => value.value.clone().into_string(),
        _ => None,
    }
    .ok_or_else(|| DbError::Unsupported("INTERVAL takes a string literal".into()))?;
    let count = |scale: i64| {
        text.trim()
            .parse::<i64>()
            .ok()
            .and_then(|v| v.checked_mul(scale))
            .ok_or_else(|| DbError::TypeMismatch(format!("invalid interval value `{text}`")))
    };
    let months = |scale: i64| {
        i32::try_from(count(scale)?)
            .map(Value::IntervalYm)
            .map_err(|_| DbError::TypeMismatch("interval out of range".into()))
    };
    match (&interval.leading_field, &interval.last_field) {
        (Some(Field::Year), Some(Field::Month)) => {
            parse_interval_ym(&text).map(Value::IntervalYm)
        }
        (Some(Field::Day), Some(Field::Second)) => {
            parse_interval_ds(&text).map(Value::IntervalDs)
        }
        (Some(Field::Year), None) => months(12),
        (Some(Field::Month), None) => months(1),
        (Some(Field::Day), None) => count(86_400_000_000).map(Value::IntervalDs),
        (Some(Field::Hour), None) => count(3_600_000_000).map(Value::IntervalDs),
        (Some(Field::Minute), None) => count(60_000_000).map(Value::IntervalDs),
        (Some(Field::Second), None) => count(1_000_000).map(Value::IntervalDs),
        _ => Err(DbError::Unsupported(
            "this INTERVAL qualifier is not supported".into(),
        )),
    }
}

/// The one parser-to-IR conversion for unary operators. Anything the engine
/// cannot evaluate is rejected here.
fn ir_unary_op(op: &sqlparser::ast::UnaryOperator) -> Result<UnaryOp, DbError> {
    use sqlparser::ast::UnaryOperator as P;
    Ok(match op {
        P::Minus => UnaryOp::Minus,
        P::Plus => UnaryOp::Plus,
        P::Not | P::BangNot => UnaryOp::Not,
        _ => {
            return Err(DbError::Unsupported(format!(
                "unsupported unary operator `{op}`"
            )))
        }
    })
}

/// The one parser-to-IR conversion for binary operators. Anything the engine
/// cannot evaluate is rejected here.
fn ir_binary_op(op: &BinaryOperator) -> Result<BinaryOp, DbError> {
    use BinaryOperator as P;
    Ok(match op {
        P::Eq => BinaryOp::Eq,
        P::NotEq => BinaryOp::NotEq,
        P::Lt => BinaryOp::Lt,
        P::LtEq => BinaryOp::LtEq,
        P::Gt => BinaryOp::Gt,
        P::GtEq => BinaryOp::GtEq,
        P::And => BinaryOp::And,
        P::Or => BinaryOp::Or,
        P::Plus => BinaryOp::Plus,
        P::Minus => BinaryOp::Minus,
        P::Multiply => BinaryOp::Multiply,
        P::Divide => BinaryOp::Divide,
        P::Modulo => BinaryOp::Modulo,
        P::StringConcat => BinaryOp::StringConcat,
        _ => {
            return Err(DbError::Unsupported(format!(
                "unsupported binary operator `{op}`"
            )))
        }
    })
}

#[cfg(test)]
mod builtin_tests {
    use crate::expr::Binder;
    use trixdb_core::{DbError, Decimal, Row, Value};
    use trixdb_ir::Scope;
    use trixdb_frontend_support::bind::BindLayout;
    use trixdb_core::Dialect;
    use crate::LanguageState;
    use sqlparser::ast::{SelectItem, SetExpr, Statement};
    use sqlparser::dialect::{MySqlDialect, OracleDialect};
    use sqlparser::parser::Parser;

    fn eval_sql(dialect: Dialect, sql: &str) -> Result<Value, DbError> {
        let config = match dialect {
            Dialect::Oracle => LanguageState::oracle(),
            Dialect::MySql => LanguageState::mysql(),
        };
        let stmts = match dialect {
            Dialect::Oracle => Parser::parse_sql(&OracleDialect {}, sql).unwrap(),
            Dialect::MySql => Parser::parse_sql(&MySqlDialect {}, sql).unwrap(),
        };
        let Statement::Query(query) = &stmts[0] else {
            panic!("expected SELECT");
        };
        let SetExpr::Select(select) = query.body.as_ref() else {
            panic!("expected Select");
        };
        let SelectItem::UnnamedExpr(expr) = &select.projection[0] else {
            panic!("expected unnamed expr");
        };
        let layout = BindLayout::default();
        let mut binder = Binder::new(&[], &config, &layout);
        let bound = binder.bind(expr, &Scope::empty_row())?;
        bound.eval(&Row::new(vec![]))
    }

    #[test]
    fn trim_ltrim_rtrim_and_strings() {
        for dialect in [Dialect::Oracle, Dialect::MySql] {
            assert_eq!(
                eval_sql(dialect, "SELECT TRIM('  hello  ') FROM dual").unwrap(),
                Value::Varchar("hello".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT TRIM(BOTH 'x' FROM 'xxhelloxx') FROM dual").unwrap(),
                Value::Varchar("hello".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT TRIM(LEADING '0' FROM '00420') FROM dual").unwrap(),
                Value::Varchar("420".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT TRIM(TRAILING '!' FROM '!hi!!') FROM dual").unwrap(),
                Value::Varchar("!hi".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT LTRIM('xxabc', 'x') FROM dual").unwrap(),
                Value::Varchar("abc".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT RTRIM('abcyx', 'xy') FROM dual").unwrap(),
                Value::Varchar("abc".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT LPAD('42', 5, '0') FROM dual").unwrap(),
                Value::Varchar("00042".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT RPAD('hi', 5, '._') FROM dual").unwrap(),
                Value::Varchar("hi._.".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT LEFT('abcdef', 3) FROM dual").unwrap(),
                Value::Varchar("abc".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT RIGHT('abcdef', 2) FROM dual").unwrap(),
                Value::Varchar("ef".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT INITCAP('hELLO wORLD-test') FROM dual").unwrap(),
                Value::Varchar("Hello World-Test".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT ASCII('A') FROM dual").unwrap(),
                Value::Int64(65)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT REVERSE('stressed') FROM dual").unwrap(),
                Value::Varchar("desserts".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT POSITION('lo' IN 'hello') FROM dual").unwrap(),
                Value::Int64(4)
            );
        }

        // Dialect-specific REPLACE empty/NULL & CHR/CHAR & INSTR
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT REPLACE('abc', 'b', '') FROM dual").unwrap(),
            Value::Varchar("ac".into())
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT REPLACE('abc', 'b') FROM dual").unwrap(),
            Value::Varchar("ac".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT REPLACE('abc', 'b', '')").unwrap(),
            Value::Varchar("ac".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT REPLACE('abc', 'b', NULL)").unwrap(),
            Value::Null
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT CHR(65) FROM dual").unwrap(),
            Value::Varchar("A".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT CHAR(72, 105)").unwrap(),
            Value::Varchar("Hi".into())
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT INSTR('CORPORATE FLOOR', 'OR', -3, 2) FROM dual"
            )
            .unwrap(),
            Value::Int64(2)
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT INSTR('foobarbar', 'bar')").unwrap(),
            Value::Int64(4)
        );
    }

    #[test]
    fn math_nulls_and_conditionals() {
        for dialect in [Dialect::Oracle, Dialect::MySql] {
            assert_eq!(
                eval_sql(dialect, "SELECT ROUND(12.345, 2) FROM dual").unwrap(),
                Value::Decimal(Decimal::new(1235, 2))
            );
            assert_eq!(
                eval_sql(dialect, "SELECT ROUND(155, -1) FROM dual").unwrap(),
                Value::Int64(160)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT FLOOR(-2.3) FROM dual").unwrap(),
                Value::Decimal(Decimal::new(-3, 0))
            );
            assert_eq!(
                eval_sql(dialect, "SELECT CEIL(-2.3) FROM dual").unwrap(),
                Value::Decimal(Decimal::new(-2, 0))
            );
            assert_eq!(
                eval_sql(dialect, "SELECT CEILING(2.1) FROM dual").unwrap(),
                Value::Decimal(Decimal::new(3, 0))
            );
            assert_eq!(
                eval_sql(dialect, "SELECT ABS(-42) FROM dual").unwrap(),
                Value::Int64(42)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT MOD(10, 3) FROM dual").unwrap(),
                Value::Int64(1)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT POWER(2, 3) FROM dual").unwrap(),
                Value::Float64(8.0)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT POW(3, 2) FROM dual").unwrap(),
                Value::Float64(9.0)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT SQRT(9) FROM dual").unwrap(),
                Value::Float64(3.0)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT SIGN(-7) FROM dual").unwrap(),
                Value::Int64(-1)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT GREATEST(1, 5, 3) FROM dual").unwrap(),
                Value::Int64(5)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT LEAST(1, NULL, 3) FROM dual").unwrap(),
                Value::Null
            );
            assert_eq!(
                eval_sql(dialect, "SELECT NULLIF(5, 5) FROM dual").unwrap(),
                Value::Null
            );
            assert_eq!(
                eval_sql(dialect, "SELECT NULLIF(5, 6) FROM dual").unwrap(),
                Value::Int64(5)
            );
        }

        // Dialect-specific MOD(x, 0), SQRT(-1), NVL2, IFNULL, IF
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT MOD(10, 0) FROM dual").unwrap(),
            Value::Int64(10)
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT MOD(10, 0)").unwrap(),
            Value::Null
        );
        assert!(eval_sql(Dialect::Oracle, "SELECT SQRT(-1) FROM dual").is_err());
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT SQRT(-1)").unwrap(),
            Value::Null
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT NVL2(1, 'yes', 'no') FROM dual").unwrap(),
            Value::Varchar("yes".into())
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT NVL2(NULL, 'yes', 'no') FROM dual").unwrap(),
            Value::Varchar("no".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT IFNULL(NULL, 9)").unwrap(),
            Value::Int64(9)
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT IF(1 > 0, 'ok', 'bad')").unwrap(),
            Value::Varchar("ok".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT IF(NULL, 'ok', 'bad')").unwrap(),
            Value::Varchar("bad".into())
        );
    }

    #[test]
    fn oracle_conversions_dates_and_arithmetic() {
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT TO_NUMBER('42') FROM dual").unwrap(),
            Value::Int64(42)
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT TO_NUMBER('$1,234.50', '$999,999.99') FROM dual"
            )
            .unwrap(),
            Value::Decimal(Decimal::new(123450, 2))
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT TO_NUMBER('FF', 'XX') FROM dual").unwrap(),
            Value::Int64(255)
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT TO_TIMESTAMP('2024-02-29 12:30:45.123456', 'YYYY-MM-DD HH24:MI:SS.FF6') FROM dual"
            )
            .unwrap(),
            eval_sql(
                Dialect::Oracle,
                "SELECT TIMESTAMP '2024-02-29 12:30:45.123456' FROM dual"
            )
            .unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT ADD_MONTHS(DATE '2024-01-31', 1) FROM dual"
            )
            .unwrap(),
            eval_sql(Dialect::Oracle, "SELECT DATE '2024-02-29' FROM dual").unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT LAST_DAY(TIMESTAMP '2024-02-10 15:30:00') FROM dual"
            )
            .unwrap(),
            eval_sql(
                Dialect::Oracle,
                "SELECT TIMESTAMP '2024-02-29 15:30:00' FROM dual"
            )
            .unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::MySql,
                "SELECT LAST_DAY('2024-02-10 15:30:00')"
            )
            .unwrap(),
            eval_sql(Dialect::MySql, "SELECT DATE '2024-02-29'").unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT EXTRACT(YEAR FROM DATE '2024-07-15') FROM dual"
            )
            .unwrap(),
            Value::Int64(2024)
        );
        assert_eq!(
            eval_sql(
                Dialect::MySql,
                "SELECT EXTRACT(MONTH FROM TIMESTAMP '2024-07-15 10:20:30')"
            )
            .unwrap(),
            Value::Int64(7)
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT DATE '2024-01-01' + 0.5 FROM dual"
            )
            .unwrap(),
            eval_sql(
                Dialect::Oracle,
                "SELECT TIMESTAMP '2024-01-01 12:00:00' FROM dual"
            )
            .unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT DATE '2024-01-05' - DATE '2024-01-01' FROM dual"
            )
            .unwrap(),
            Value::Decimal(Decimal::from(4))
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT TIMESTAMP '2024-01-02 12:00:00' - TIMESTAMP '2024-01-01 00:00:00' FROM dual"
            )
            .unwrap(),
            Value::IntervalDs(129_600_000_000)
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT CAST(TIMESTAMP '2024-01-02 12:00:00' AS DATE) - DATE '2024-01-01' FROM dual"
            )
            .unwrap(),
            Value::Decimal(Decimal::new(15, 1))
        );
    }
}

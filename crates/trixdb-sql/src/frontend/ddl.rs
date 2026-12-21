//! Table definitions lowered from the syntax tree: what a column and a
//! constraint declare, under the names, types and vendor options the calling
//! frontend reads through [`DdlRules`]. The engine resolves and persists them.

use trixdb_catalog::{IndexAttributes, IndexKind, Label};
use trixdb_compiler_port::schema::ColumnOptions;
use trixdb_core::{ConstraintState, DataType, DbError, Rule};
use trixdb_syntax::ast::{
    ColumnDef, ColumnOption, ColumnOptionDef, ConstraintAttributes, ConstraintKind,
    DataType as AstDataType, Expr, Function, FunctionArg, FunctionArguments, Ident,
    IdentityGenerated, IndexColumn, IndexOptions, KeyParts, References, SequenceOption, Stored,
    TableConstraint, Value as AstValue,
};
use trixdb_syntax::visit::visit_expressions;

/// How a frontend reads a column definition.
pub trait DdlRules {
    fn name(&self, ident: &Ident) -> String;

    /// The name of a constraint or an index, with the spelling it is shown in
    /// when that is not its resolution key.
    fn label(&self, ident: &Ident) -> Label {
        Label {
            key: self.name(ident),
            spelling: String::new(),
        }
    }

    /// `UNIQUE` declares an index, whose keys may be prefixes, descending or
    /// expressions.
    fn unique_is_index(&self) -> bool {
        false
    }

    /// Whether `ON UPDATE expr` sets the column to the statement time.
    fn updates_to_now(&self, expr: &Expr, _data_type: Option<&DataType>) -> Result<bool, DbError> {
        Err(DbError::Unsupported(format!(
            "column option `ON UPDATE {expr}` is not supported"
        )))
    }

    fn data_type(&self, ast: &AstDataType) -> Result<DataType, DbError>;

    /// The declared type spelling the column keeps and enforces, if the
    /// frontend keeps one.
    fn declared_type(&self, ast: &AstDataType) -> Option<String>;

    /// Whether this dialect understands Oracle's `DEFERRABLE` and
    /// `INITIALLY DEFERRED` constraint characteristics.
    fn supports_deferrable(&self) -> bool {
        false
    }
}

/// When an identity column takes a generated value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityKind {
    Always,
    ByDefault,
    ByDefaultOnNull,
    /// Generates for an omitted, NULL or zero value and continues after the
    /// largest value supplied.
    AutoIncrement,
}

#[derive(Debug, Clone)]
pub struct IdentitySpec {
    pub kind: IdentityKind,
    pub options: Vec<SequenceOption>,
}

/// A constraint with resolved names; columns are named, not yet numbered.
#[derive(Debug, Clone)]
pub enum ConstraintSpec {
    PrimaryKey {
        name: Option<Label>,
        columns: Vec<String>,
        state: ConstraintState,
    },
    Unique {
        name: Option<Label>,
        columns: Vec<String>,
        state: ConstraintState,
    },
    /// An index declared inside the table.
    Index(Box<IndexSpec>),
    Check {
        name: Option<Label>,
        /// Set for a column-level constraint, which may only name its column.
        column: Option<String>,
        check: Stored,
        state: ConstraintState,
    },
    ForeignKey {
        name: Option<Label>,
        index_name: Option<Ident>,
        columns: Vec<String>,
        key: Box<References>,
        state: ConstraintState,
    },
}

#[derive(Debug, Clone)]
pub struct IndexSpec {
    pub name: Option<Label>,
    pub kind: IndexKind,
    pub unique: bool,
    /// The index was declared by a `UNIQUE` constraint inside a table
    /// definition and so also has a constraint row.
    pub declared_constraint: bool,
    /// Keys with their descending flag.
    pub keys: Vec<(KeySpec, bool)>,
    pub attributes: IndexAttributes,
}

#[derive(Debug, Clone)]
pub enum KeySpec {
    Column { name: String, prefix: Option<u32> },
    Expression(Box<Stored>),
}

#[derive(Debug, Clone)]
pub struct ColumnSpec {
    pub name: String,
    /// `None` when the definition names no type.
    pub data_type: Option<DataType>,
    pub declared_type: Option<String>,
    pub nullable: bool,
    pub default: Option<Stored>,
    pub default_on_null: bool,
    /// A virtual column's expression.
    pub generated: Option<Stored>,
    pub identity: Option<IdentitySpec>,
    /// The column-level constraints, in written order.
    pub constraints: Vec<ConstraintSpec>,
    pub options: ColumnOptions,
}

/// A change to an existing column, from `MODIFY` or `ALTER COLUMN`.
#[derive(Debug, Clone)]
pub struct ColumnChange {
    pub name: String,
    pub data_type: Option<DataType>,
    /// The declared spelling a new type keeps, if the frontend keeps one.
    pub declared_type: Option<String>,
    /// Applied in written order, after the type.
    pub edits: Vec<ColumnEdit>,
    pub default_on_null: bool,
    pub options: ColumnOptions,
    pub auto_increment: bool,
}

#[derive(Debug, Clone)]
pub enum ColumnEdit {
    NotNull,
    Null,
    Default(Stored),
}

/// A change reads its clauses as a column definition does, and says which of
/// them were written.
pub fn lower_change(rules: &impl DdlRules, column: &ColumnDef) -> Result<ColumnChange, DbError> {
    let edits = column
        .options
        .iter()
        .filter_map(|option| match &option.option {
            ColumnOption::NotNull => Some(ColumnEdit::NotNull),
            ColumnOption::Null => Some(ColumnEdit::Null),
            ColumnOption::Default { value, .. } => Some(ColumnEdit::Default(value.clone())),
            _ => None,
        })
        .collect();
    let spec = lower_column(rules, column)?;
    Ok(ColumnChange {
        name: spec.name,
        data_type: spec.data_type,
        declared_type: spec.declared_type,
        edits,
        default_on_null: spec.default_on_null,
        options: spec.options,
        auto_increment: spec
            .identity
            .is_some_and(|identity| identity.kind == IdentityKind::AutoIncrement),
    })
}

pub fn lower_column(rules: &impl DdlRules, column: &ColumnDef) -> Result<ColumnSpec, DbError> {
    let data_type = column
        .data_type
        .as_ref()
        .map(|data_type| rules.data_type(data_type))
        .transpose()?;
    let numeric = matches!(data_type, Some(DataType::Decimal { .. } | DataType::Int64));
    let mut spec = ColumnSpec {
        name: rules.name(&column.name),
        data_type,
        declared_type: column
            .data_type
            .as_ref()
            .and_then(|data_type| rules.declared_type(data_type)),
        nullable: true,
        default: None,
        default_on_null: false,
        generated: None,
        identity: None,
        constraints: Vec::new(),
        options: ColumnOptions::default(),
    };
    for ColumnOptionDef {
        name,
        option,
        state,
    } in &column.options
    {
        let label = || name.as_ref().map(|ident| rules.label(ident));
        match option {
            ColumnOption::Null => spec.nullable = true,
            // The catalog keeps no state for NOT NULL: one that is not checked
            // is none, and a named one would have to be shown.
            ColumnOption::NotNull if state.enabled == Some(false) => {
                if name.is_some() {
                    return Err(DbError::Unsupported(
                        "named NOT NULL constraint state `DISABLE` is not supported".into(),
                    ));
                }
            }
            ColumnOption::NotNull => spec.nullable = false,
            ColumnOption::Default { value, on_null } => {
                if spec.identity.is_some() || spec.generated.is_some() {
                    return Err(DbError::Rule(Rule::DefaultWithGenerated));
                }
                reject_parameters(&value.expr, "stored column defaults")?;
                spec.default = Some(value.clone());
                spec.default_on_null = *on_null;
            }
            ColumnOption::Generated { expr, stored } => {
                if spec.default.is_some() {
                    return Err(DbError::Rule(Rule::DefaultWithGenerated));
                }
                if *stored && !rules.unique_is_index() {
                    return Err(DbError::Unsupported(
                        "STORED generated columns are not supported; use VIRTUAL".into(),
                    ));
                }
                spec.options.stored = *stored;
                reject_parameters(&expr.expr, "virtual column expressions")?;
                spec.generated = Some(expr.clone());
            }
            ColumnOption::Identity { generated, options } => {
                if spec.default.is_some() {
                    return Err(DbError::Rule(Rule::DefaultWithGenerated));
                }
                if !numeric {
                    return Err(DbError::TypeMismatch(
                        "identity column must have a numeric data type".into(),
                    ));
                }
                spec.nullable = false;
                spec.identity = Some(IdentitySpec {
                    kind: match generated {
                        IdentityGenerated::Always => IdentityKind::Always,
                        IdentityGenerated::ByDefault => IdentityKind::ByDefault,
                        IdentityGenerated::ByDefaultOnNull => IdentityKind::ByDefaultOnNull,
                    },
                    options: options.clone(),
                });
            }
            ColumnOption::AutoIncrement => {
                if !numeric && !matches!(spec.data_type, Some(DataType::Unsigned { .. })) {
                    return Err(DbError::TypeMismatch(
                        "AUTO_INCREMENT column must have a numeric data type".into(),
                    ));
                }
                spec.identity = Some(IdentitySpec {
                    kind: IdentityKind::AutoIncrement,
                    options: Vec::new(),
                });
            }
            ColumnOption::PrimaryKey => {
                let state = constraint_state(rules, *state)?;
                spec.constraints.push(ConstraintSpec::PrimaryKey {
                    name: label(),
                    columns: vec![spec.name.clone()],
                    state,
                });
            }
            ColumnOption::Unique if rules.unique_is_index() => {
                spec.constraints
                    .push(ConstraintSpec::Index(Box::new(IndexSpec {
                        name: label(),
                        kind: IndexKind::Secondary,
                        unique: true,
                        declared_constraint: true,
                        keys: vec![(
                            KeySpec::Column {
                                name: spec.name.clone(),
                                prefix: None,
                            },
                            false,
                        )],
                        attributes: IndexAttributes::default(),
                    })));
            }
            ColumnOption::Unique => {
                let state = constraint_state(rules, *state)?;
                spec.constraints.push(ConstraintSpec::Unique {
                    name: label(),
                    columns: vec![spec.name.clone()],
                    state,
                });
            }
            ColumnOption::Check(check) => spec.constraints.push(ConstraintSpec::Check {
                name: label(),
                column: Some(spec.name.clone()),
                state: constraint_state(rules, *state)?,
                check: check.clone(),
            }),
            ColumnOption::ForeignKey(key) => spec.constraints.push(ConstraintSpec::ForeignKey {
                name: label(),
                index_name: None,
                columns: vec![spec.name.clone()],
                state: constraint_state(rules, *state)?,
                key: key.clone(),
            }),
            ColumnOption::Comment(text) => spec.options.comment = Some(text.to_string()),
            ColumnOption::Invisible => spec.options.invisible = true,
            ColumnOption::Visible => {}
            ColumnOption::OnUpdate(expr) => {
                spec.options.on_update_now = rules.updates_to_now(expr, spec.data_type.as_ref())?;
            }
            ColumnOption::CharacterSet(name) => {
                return Err(DbError::Unsupported(format!(
                    "column option `CHARACTER SET {name}` is not supported"
                )));
            }
            ColumnOption::Collation(name) => {
                return Err(DbError::Unsupported(format!(
                    "column option `COLLATE {name}` is not supported"
                )));
            }
        }
    }
    Ok(spec)
}

pub fn lower_constraint(
    rules: &impl DdlRules,
    constraint: &TableConstraint,
) -> Result<ConstraintSpec, DbError> {
    let label = |ident: Option<&Ident>| ident.map(|ident| rules.label(ident));
    let name = constraint.name.as_ref();
    let state = constraint_state(rules, constraint.state)?;
    let index = |name, kind, key: &KeyParts, attributes| {
        Ok(ConstraintSpec::Index(Box::new(IndexSpec {
            name: label(name),
            kind,
            unique: false,
            declared_constraint: false,
            keys: index_keys(rules, &key.columns)?,
            attributes,
        })))
    };
    match &constraint.kind {
        ConstraintKind::PrimaryKey(key) => Ok(ConstraintSpec::PrimaryKey {
            name: label(name),
            columns: index_column_names(rules, &key.columns)?,
            state,
        }),
        ConstraintKind::Unique(key) if rules.unique_is_index() => {
            if let (Some(constraint), Some(index)) = (name, &key.index_name)
                && rules.name(constraint) != rules.name(index)
            {
                return Err(DbError::Unsupported(
                    "different unique constraint and index names are not supported".into(),
                ));
            }
            if key.options.hash {
                return Err(DbError::Unsupported(
                    "unique index type or NULL policy is not supported".into(),
                ));
            }
            Ok(ConstraintSpec::Index(Box::new(IndexSpec {
                name: label(key.index_name.as_ref().or(name)),
                kind: IndexKind::Secondary,
                unique: true,
                declared_constraint: true,
                keys: index_keys(rules, &key.columns)?,
                attributes: index_attributes(&key.options),
            })))
        }
        ConstraintKind::Unique(key) => Ok(ConstraintSpec::Unique {
            name: label(name.or(key.index_name.as_ref())),
            columns: index_column_names(rules, &key.columns)?,
            state,
        }),
        ConstraintKind::Index(key) => index(
            key.index_name.as_ref(),
            IndexKind::Secondary,
            key,
            index_attributes(&key.options),
        ),
        ConstraintKind::Fulltext(key) => index(
            key.index_name.as_ref(),
            IndexKind::Fulltext,
            key,
            index_attributes(&key.options),
        ),
        ConstraintKind::Spatial(key) => index(
            key.index_name.as_ref(),
            IndexKind::Secondary,
            key,
            IndexAttributes {
                spatial: true,
                ..index_attributes(&key.options)
            },
        ),
        ConstraintKind::Check(check) => Ok(ConstraintSpec::Check {
            name: label(name),
            column: None,
            state,
            check: check.clone(),
        }),
        ConstraintKind::ForeignKey {
            index_name,
            columns,
            references,
        } => Ok(ConstraintSpec::ForeignKey {
            name: label(name),
            index_name: index_name.clone(),
            columns: columns.iter().map(|ident| rules.name(ident)).collect(),
            state,
            key: references.clone(),
        }),
    }
}

/// What the options of an index declare. Its algorithm is always a tree.
pub fn index_attributes(options: &IndexOptions) -> IndexAttributes {
    IndexAttributes {
        invisible: options.invisible,
        comment: options.comment.as_deref().unwrap_or_default().to_string(),
        ..IndexAttributes::default()
    }
}

/// `column`, `column(length)` and `(expression)`, each with its direction.
pub fn index_keys(
    rules: &impl DdlRules,
    columns: &[IndexColumn],
) -> Result<Vec<(KeySpec, bool)>, DbError> {
    columns
        .iter()
        .map(|column| {
            let key = match &column.key.expr {
                Expr::Identifier(ident) => KeySpec::Column {
                    name: rules.name(ident),
                    prefix: None,
                },
                Expr::Nested(expr) => {
                    reject_parameters(expr, "index expressions")?;
                    KeySpec::Expression(Box::new(Stored {
                        expr: expr.as_ref().clone(),
                        // Without the parentheses that make it an expression.
                        span: trixdb_syntax::ast::Span {
                            start: column.key.span.start + 1,
                            end: column.key.span.end - 1,
                        },
                    }))
                }
                Expr::Function(call) => match prefixed_column(call) {
                    Some((name, length)) => KeySpec::Column {
                        name: rules.name(name),
                        prefix: Some(length),
                    },
                    None => return Err(DbError::Syntax(format!("index key `{call}`"))),
                },
                other => return Err(DbError::Syntax(format!("index key `{other}`"))),
            };
            Ok((key, column.options.asc == Some(false)))
        })
        .collect()
}

/// The parts of a key such as `name(10)`, which parses as a call.
pub fn prefixed_column(call: &Function) -> Option<(&Ident, u32)> {
    let ([name], FunctionArguments::List(list)) = (call.name.0.as_slice(), &call.args) else {
        return None;
    };
    match list.args.as_slice() {
        [FunctionArg::Unnamed(Expr::Value(AstValue::Number(digits)))] => {
            digits.parse().ok().map(|length| (name, length))
        }
        _ => None,
    }
}

/// The plain column names of a key or index column list.
pub fn index_column_names(
    rules: &impl DdlRules,
    columns: &[IndexColumn],
) -> Result<Vec<String>, DbError> {
    let names = columns
        .iter()
        .map(|column| match &column.key.expr {
            Expr::Identifier(ident) => Ok(rules.name(ident)),
            other => Err(DbError::Unsupported(format!(
                "index expression `{other}` is not supported"
            ))),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if names.is_empty() {
        return Err(DbError::Syntax("index requires columns".into()));
    }
    Ok(names)
}

/// A stored expression is read again on its own, so it cannot hold a bind.
/// Refuse a placeholder in an expression a definition stores.
pub fn reject_parameters(expr: &Expr, place: &str) -> Result<(), DbError> {
    let held = visit_expressions(expr, |expr| match expr {
        Expr::Value(AstValue::Bind(_)) => std::ops::ControlFlow::Break(()),
        _ => std::ops::ControlFlow::Continue(()),
    });
    if held.is_break() {
        return Err(DbError::Unsupported(format!(
            "parameters are not supported in {place}"
        )));
    }
    Ok(())
}

fn constraint_state(
    rules: &impl DdlRules,
    written: ConstraintAttributes,
) -> Result<ConstraintState, DbError> {
    let deferred = written.initially_deferred == Some(true);
    if written.deferrable == Some(false) && deferred {
        return Err(DbError::Rule(Rule::ConstraintNotDeferrable));
    }
    if deferred {
        return Err(DbError::Unsupported(
            "INITIALLY DEFERRED constraints are not supported".into(),
        ));
    }
    let deferrable = written.deferrable == Some(true);
    if deferrable && !rules.supports_deferrable() {
        return Err(DbError::Unsupported(
            "deferrable constraints are not supported".into(),
        ));
    }
    let state = if written.enforced == Some(false) || written.enabled == Some(false) {
        ConstraintState::DISABLED
    } else if written.validated == Some(false) {
        ConstraintState::ENABLED_NOT_VALIDATED
    } else {
        ConstraintState::ENABLED_VALIDATED
    };
    // With no SET CONSTRAINTS transition, a deferrable constraint that starts
    // immediate is immediate for its whole lifetime. Recording the declared
    // characteristic is therefore dictionary truth, not a promise of deferred
    // enforcement.
    Ok(ConstraintState {
        deferrable,
        ..state
    })
}

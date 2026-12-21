//! Binding of MySQL aggregates.

use sqlparser::ast::{
    DuplicateTreatment, Expr, Function, FunctionArg, FunctionArgExpr, FunctionArgumentClause,
    FunctionArguments, Value as AstValue,
};
use trixdb_core::{DbError, Value};
use crate::frontend::lower::LowerHost;
use trixdb_ir::Scope;
use trixdb_ir::expr::{
    AggregateFunc, AggregateSpec, BoundExpr, OrderedAggregate, ScalarFunc, WindowOrderKey,
};
use trixdb_ir::mysql::{AggregateKind, Call, Class, Env, Func, Ty, aggregate_type};

use crate::dialect::mysql::expression::arguments;

/// Whether `name`, in upper case, is an aggregate.
pub fn is_aggregate(name: &str) -> bool {
    matches!(name, "COUNT" | "MIN" | "MAX") || kind(name).is_some()
}

fn kind(name: &str) -> Option<AggregateKind> {
    use AggregateKind::*;
    Some(match name {
        "SUM" => Sum,
        "AVG" => Avg,
        "BIT_AND" => BitAnd,
        "BIT_OR" => BitOr,
        "BIT_XOR" => BitXor,
        "STD" | "STDDEV" | "STDDEV_POP" => StdPop,
        "STDDEV_SAMP" => StdSamp,
        "VARIANCE" | "VAR_POP" => VarPop,
        "VAR_SAMP" => VarSamp,
        "JSON_ARRAYAGG" => JsonArray,
        "JSON_OBJECTAGG" => JsonObject,
        "GROUP_CONCAT" => GroupConcat,
        _ => return None,
    })
}

/// The aggregate `function` calls.
pub fn lower<H: LowerHost + ?Sized>(
    host: &mut H,
    function: &Function,
    name: &str,
    scope: &Scope,
) -> Result<AggregateSpec, DbError> {
    let syntax = |text: &str| DbError::Syntax(text.to_string());
    let FunctionArguments::List(list) = &function.args else {
        return Err(syntax("an aggregate needs its arguments"));
    };
    let distinct = matches!(list.duplicate_treatment, Some(DuplicateTreatment::Distinct));
    let wildcard = list.args.iter().any(|arg| {
        matches!(
            arg,
            FunctionArg::Unnamed(FunctionArgExpr::Wildcard | FunctionArgExpr::QualifiedWildcard(_))
        )
    });
    let mut args = arguments(function)
        .into_iter()
        .map(|arg| host.bind(arg, scope))
        .collect::<Result<Vec<_>, _>>()?;
    let call = |func, ty, args| BoundExpr::scalar(ScalarFunc::MySql(Call::new(func, ty)), args);
    let plain = |func, arg: Option<BoundExpr>| AggregateSpec {
        func,
        arg: arg.map(Box::new),
        distinct,
        ordered: None,
    };
    if name == "COUNT" {
        if wildcard {
            return if distinct || !args.is_empty() {
                Err(syntax("COUNT(*) stands alone"))
            } else {
                Ok(plain(AggregateFunc::Count, None))
            };
        }
        return match args.len() {
            0 => Err(syntax("COUNT needs an argument")),
            1 => Ok(plain(AggregateFunc::Count, args.pop())),
            _ if !distinct => Err(syntax("COUNT takes one argument")),
            // Rows with a NULL in any column do not count.
            _ => Ok(plain(
                AggregateFunc::Count,
                Some(call(Func::RowKey, Ty::binary(u32::MAX), args)),
            )),
        };
    }
    if wildcard || args.is_empty() {
        return Err(syntax("this aggregate takes an expression"));
    }
    let wrong_count = || DbError::Mysql {
        code: 1064,
        message: format!("{name} has a wrong number of arguments"),
    };
    if let "MIN" | "MAX" = name {
        if args.len() != 1 {
            return Err(wrong_count());
        }
        let arg = args.remove(0);
        // Members of an ENUM compare as their text here.
        let ty = Ty::of(arg.as_ref());
        let arg = if matches!(ty.class, Class::Enum | Class::Set) {
            let text = Ty {
                class: Class::Str,
                ..ty
            };
            call(Func::Typed, text, vec![arg])
        } else if ty == Ty::BOOL {
            call(
                Func::Add,
                Ty::INT,
                vec![arg, BoundExpr::literal(Value::Int64(0))],
            )
        } else {
            arg
        };
        let func = if name == "MIN" {
            AggregateFunc::Min
        } else {
            AggregateFunc::Max
        };
        return Ok(plain(func, Some(arg)));
    }
    let Some(kind) = kind(name) else {
        return Err(DbError::Internal(format!("{name} is no aggregate")));
    };
    if distinct
        && !matches!(
            kind,
            AggregateKind::Sum | AggregateKind::Avg | AggregateKind::GroupConcat
        )
    {
        return Err(syntax("this aggregate takes no DISTINCT"));
    }
    let arg = match kind {
        AggregateKind::JsonObject => {
            if args.len() != 2 {
                return Err(wrong_count());
            }
            call(Func::JsonObject, Ty::JSON, args)
        }
        // Each row contributes a text.
        AggregateKind::GroupConcat => {
            let types: Vec<Ty> = args.iter().map(|arg| Ty::of(arg.as_ref())).collect();
            let ty = trixdb_ir::mysql::concat_type(&types, host.mysql().connection_collation)?;
            call(Func::Concat, ty, args)
        }
        _ => {
            if args.len() != 1 {
                return Err(wrong_count());
            }
            args.remove(0)
        }
    };
    let of = Ty::of(arg.as_ref());
    let settings = Env::new(
        std::sync::Arc::new(host.mysql().clone()),
        trixdb_ir::mysql::Zone::Offset(0),
        0,
        Default::default(),
        Default::default(),
    );
    let ty = aggregate_type(kind, &of, &settings);
    // Arguments arrive in the form the running state works on.
    let arg = match kind {
        AggregateKind::Sum | AggregateKind::Avg if ty.class == Class::Double => {
            call(Func::Cast, Ty::DOUBLE, vec![arg])
        }
        AggregateKind::Sum | AggregateKind::Avg if of.is_temporal() => {
            call(Func::Cast, Ty::decimal(20, of.dec), vec![arg])
        }
        AggregateKind::StdPop
        | AggregateKind::StdSamp
        | AggregateKind::VarPop
        | AggregateKind::VarSamp => call(Func::Cast, Ty::DOUBLE, vec![arg]),
        AggregateKind::BitAnd | AggregateKind::BitOr | AggregateKind::BitXor
            if !of.is_binary_text() =>
        {
            let zero = BoundExpr::literal(Value::Int64(0));
            call(Func::BitOr, Ty::UINT, vec![arg, zero])
        }
        AggregateKind::JsonArray => call(Func::JsonItem, Ty::JSON, vec![arg]),
        _ => arg,
    };
    let ordered = (kind == AggregateKind::GroupConcat)
        .then(|| -> Result<_, DbError> {
            let mut separator = ",".to_string();
            let mut keys = Vec::new();
            for clause in &list.clauses {
                match clause {
                    FunctionArgumentClause::Separator(value) => {
                        separator = match &value.value {
                            AstValue::SingleQuotedString(text)
                            | AstValue::DoubleQuotedString(text) => text.clone(),
                            _ => return Err(syntax("SEPARATOR takes a string")),
                        };
                    }
                    FunctionArgumentClause::OrderBy(order) => {
                        for key in order {
                            let desc = key.options.asc == Some(false);
                            let expr = match position(&key.expr) {
                                // A number names an argument.
                                Some(at) => {
                                    let args = arguments(function);
                                    let arg = at.checked_sub(1).and_then(|at| args.get(at));
                                    let Some(arg) = arg else {
                                        return Err(DbError::Mysql {
                                            code: 1054,
                                            message: format!(
                                                "Unknown column '{at}' in 'order clause'"
                                            ),
                                        });
                                    };
                                    host.bind(arg, scope)?
                                }
                                None => host.bind(&key.expr, scope)?,
                            };
                            keys.push(WindowOrderKey {
                                expr,
                                desc,
                                nulls_first: !desc,
                            });
                        }
                    }
                    _ => return Err(syntax("this clause is not MySQL's")),
                }
            }
            let reverse_ties = !keys.is_empty();
            Ok(Box::new(OrderedAggregate {
                separator,
                fraction: 0.0,
                keys,
                reverse_ties,
            }))
        })
        .transpose()?;
    Ok(AggregateSpec {
        func: AggregateFunc::MySql(kind, ty),
        arg: Some(Box::new(arg)),
        distinct,
        ordered,
    })
}

fn position(expr: &Expr) -> Option<usize> {
    match expr {
        Expr::Value(value) => match &value.value {
            AstValue::Number(text, _) => text.parse().ok(),
            _ => None,
        },
        _ => None,
    }
}

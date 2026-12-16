//! The closed model of builtin scalar calls: what a spelling resolves to, how
//! many arguments it takes and whether it may be re-evaluated to the same
//! value. Each frontend owns its spellings; only the shared ones live here.

use super::{
    ExtremumNullMode, MySqlFunc, OracleFunc, ScalarFunc, TrimSide,
};

/// What a builtin spelling lowers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Builtin {
    /// An ordinary row-evaluated scalar operation.
    Scalar(ScalarFunc),
    /// A statement-clock reading substituted as a literal at bind time.
    StatementTimestamp,
    /// `NVL2(expr, if_not_null, if_null)`, lowered to `CASE`.
    Nvl2,
    /// `IF(cond, then_expr, else_expr)`, lowered to `CASE`.
    If,
}

/// Whether evaluating a builtin again may give another result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Determinism {
    /// A function of its arguments and the definition context.
    Deterministic,
    /// Fixed within one statement, different across statements.
    StatementStable,
    /// Different on every call.
    Volatile,
}

impl Builtin {
    pub fn determinism(self) -> Determinism {
        match self {
            Self::StatementTimestamp => Determinism::StatementStable,
            Self::Scalar(
                ScalarFunc::Oracle(OracleFunc::SysGuid) | ScalarFunc::MySql(MySqlFunc::Uuid),
            ) => Determinism::Volatile,
            Self::Scalar(_) | Self::Nvl2 | Self::If => Determinism::Deterministic,
        }
    }
}

/// A resolved spelling with its arity contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinDef {
    pub kind: Builtin,
    pub min_args: usize,
    pub max_args: usize,
}

impl BuiltinDef {
    pub const fn new(kind: Builtin, min_args: usize, max_args: usize) -> Self {
        Self {
            kind,
            min_args,
            max_args,
        }
    }

    pub const fn scalar(func: ScalarFunc, min_args: usize, max_args: usize) -> Self {
        Self::new(Builtin::Scalar(func), min_args, max_args)
    }

    pub const fn clock() -> Self {
        Self::new(Builtin::StatementTimestamp, 0, 0)
    }
}

/// Spellings every frontend shares with the same meaning.
pub fn common_builtin(name: &str) -> Option<BuiltinDef> {
    let scalar = BuiltinDef::scalar;
    match name {
        "COALESCE" => Some(scalar(ScalarFunc::Coalesce, 1, usize::MAX)),
        "UPPER" => Some(scalar(ScalarFunc::Upper, 1, 1)),
        "LOWER" => Some(scalar(ScalarFunc::Lower, 1, 1)),
        "LENGTH" => Some(scalar(ScalarFunc::Length, 1, 1)),
        // SUBSTR/SUBSTRING share 1-based positioning with negative counts
        // from the end across both supported dialects.
        "SUBSTR" | "SUBSTRING" => Some(scalar(ScalarFunc::Substr, 2, 3)),
        "TRIM" => Some(scalar(ScalarFunc::Trim(TrimSide::Both), 1, 2)),
        "LTRIM" => Some(scalar(ScalarFunc::Trim(TrimSide::Leading), 1, 2)),
        "RTRIM" => Some(scalar(ScalarFunc::Trim(TrimSide::Trailing), 1, 2)),
        "LPAD" => Some(scalar(ScalarFunc::Lpad, 2, 3)),
        "RPAD" => Some(scalar(ScalarFunc::Rpad, 2, 3)),
        "LEFT" => Some(scalar(ScalarFunc::Left, 2, 2)),
        "RIGHT" => Some(scalar(ScalarFunc::Right, 2, 2)),
        "INITCAP" => Some(scalar(ScalarFunc::Initcap, 1, 1)),
        "ASCII" => Some(scalar(ScalarFunc::Ascii, 1, 1)),
        "REVERSE" => Some(scalar(ScalarFunc::Reverse, 1, 1)),
        "ROUND" => Some(scalar(ScalarFunc::Round, 1, 2)),
        "FLOOR" => Some(scalar(ScalarFunc::Floor, 1, 1)),
        "CEIL" | "CEILING" => Some(scalar(ScalarFunc::Ceil, 1, 1)),
        "ABS" => Some(scalar(ScalarFunc::Abs, 1, 1)),
        "POWER" | "POW" => Some(scalar(ScalarFunc::Power, 2, 2)),
        "SIGN" => Some(scalar(ScalarFunc::Sign, 1, 1)),
        "GREATEST" => Some(scalar(
            ScalarFunc::Greatest(ExtremumNullMode::ReturnNullIfAnyNull),
            1,
            usize::MAX,
        )),
        "LEAST" => Some(scalar(
            ScalarFunc::Least(ExtremumNullMode::ReturnNullIfAnyNull),
            1,
            usize::MAX,
        )),
        "NULLIF" => Some(scalar(ScalarFunc::NullIf, 2, 2)),
        _ => None,
    }
}

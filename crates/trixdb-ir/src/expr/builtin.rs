//! The closed model of builtin calls: what a spelling resolves to and,
//! for each operation, its parameter types, NULL behavior, evaluation order and
//! effects. Result types are inferred by [`super::scalar_data_type`]. Each
//! frontend owns its spellings and arity; only the shared ones live here.

use trixdb_core::DataType;

use super::{
    AggregateFunc, ConcatMode, ExprKind, ExprRef, ExtremumNullMode, OracleFunc, ScalarFunc,
    TrimSide, WindowFunc,
};

/// The values a parameter takes without a conversion that can fail. NULL is
/// admitted everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamClass {
    Any,
    Text,
    Numeric,
    Temporal,
    Binary,
}

impl ParamClass {
    pub fn admits(self, data_type: &DataType) -> bool {
        match self {
            Self::Any => true,
            Self::Text => data_type.is_text(),
            Self::Numeric => {
                !matches!(data_type, DataType::Unsigned { .. }) && data_type.is_numeric()
            }
            Self::Temporal => data_type.is_temporal(),
            Self::Binary => matches!(data_type, DataType::Bytes | DataType::Raw { .. }),
        }
    }
}

/// The typed parameter list of one spelling. Arguments past the last listed
/// class repeat it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signature {
    pub params: &'static [ParamClass],
    pub min_args: usize,
    pub max_args: usize,
}

impl Signature {
    pub fn accepts_count(&self, count: usize) -> bool {
        (self.min_args..=self.max_args).contains(&count)
    }
}

/// Whether a NULL argument alone decides the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NullBehavior {
    /// A NULL in any argument gives NULL.
    Strict,
    /// The operation reads NULL arguments itself.
    CalledOnNull,
}

/// When arguments are evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evaluation {
    /// Every argument, left to right, before the operation.
    Eager,
    /// Left to right, only as far as the result needs.
    ShortCircuit,
}

/// What evaluating a call does besides computing from its arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effects {
    /// Reads the statement clock.
    pub reads_clock: bool,
    /// Draws fresh entropy.
    pub draws_entropy: bool,
    /// May raise for arguments its signature admits.
    pub can_fail: bool,
}

impl ScalarFunc {
    /// The parameter classes of the operation.
    pub fn parameters(self) -> &'static [ParamClass] {
        use ParamClass::{Any, Binary, Numeric, Temporal, Text};
        match self {
            Self::Upper | Self::Lower | Self::Initcap | Self::Ascii | Self::Reverse => &[Text],
            Self::Substr => &[Text, Numeric, Numeric],
            Self::Lpad | Self::Rpad => &[Text, Numeric, Text],
            Self::Left | Self::Right => &[Text, Numeric],
            Self::Chr | Self::Char | Self::Sqrt(_) | Self::Power | Self::Mod(_) => &[Numeric],
            Self::Trim(_) | Self::Replace(_) | Self::Instr => &[Any],
            Self::AddMonths => &[Temporal, Numeric],
            Self::TimestampDiff | Self::DateDiffDays => &[Temporal],
            Self::DateAddDays | Self::DateSubDays => &[Temporal, Numeric],
            Self::Oracle(OracleFunc::HexToRaw) => &[Text],
            Self::Oracle(OracleFunc::RawToHex) => &[Binary],
            _ => &[Any],
        }
    }

    pub fn null_behavior(self) -> NullBehavior {
        match self {
            Self::Upper
            | Self::Lower
            | Self::Length
            | Self::Initcap
            | Self::Ascii
            | Self::Reverse
            | Self::Chr
            | Self::Substr
            | Self::Trunc
            | Self::Power
            | Self::Sqrt(_)
            | Self::TimestampDiff
            | Self::UuidV7Min
            | Self::UuidV7Max
            | Self::Concat(ConcatMode::MysqlPropagateNull) => NullBehavior::Strict,
            _ => NullBehavior::CalledOnNull,
        }
    }

    pub fn evaluation(self) -> Evaluation {
        match self {
            Self::Nvl | Self::Coalesce | Self::Decode => Evaluation::ShortCircuit,
            _ => Evaluation::Eager,
        }
    }

    pub fn effects(self) -> Effects {
        let draws_entropy = matches!(
            self,
            Self::Oracle(OracleFunc::SysGuid) | Self::UuidV4 | Self::UuidV7
        ) || matches!(self, Self::MySql(call) if call.is_volatile());
        let can_fail = !matches!(
            self,
            Self::Nvl
                | Self::Coalesce
                | Self::Upper
                | Self::Lower
                | Self::Initcap
                | Self::Ascii
                | Self::Reverse
                | Self::Concat(_)
        );
        Effects {
            reads_clock: matches!(self, Self::UuidV7)
                || matches!(self, Self::MySql(call) if call.reads_statement()),
            draws_entropy,
            can_fail,
        }
    }
}

/// Whether evaluating `expr` can be skipped without changing what the statement
/// does: it neither raises nor draws entropy.
pub fn is_discardable<'a>(expr: impl Into<ExprRef<'a>>) -> bool {
    match expr.into().node() {
        ExprKind::Literal(_) | ExprKind::Column { .. } => true,
        ExprKind::Scalar { func, args } => {
            let effects = func.effects();
            let params = func.parameters();
            !effects.can_fail
                && !effects.draws_entropy
                && args.iter().enumerate().all(|(at, arg)| {
                    is_discardable(arg)
                        && params
                            .get(at)
                            .or(params.last())
                            .is_some_and(|class| class.admits(&arg.data_type()))
                })
        }
        _ => false,
    }
}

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
    /// An aggregate over a group, or over a window frame with `OVER`.
    Aggregate(AggregateFunc),
    /// A function that exists only with `OVER`.
    Window(WindowKind),
}

/// The window-only operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowKind {
    RowNumber,
    Rank,
    DenseRank,
    PercentRank,
    CumeDist,
    Ntile,
    Lag,
    Lead,
    FirstValue,
    LastValue,
    NthValue,
    RatioToReport,
}

impl WindowKind {
    /// Whether the operation is defined only over an ordered window.
    pub fn needs_order(self) -> bool {
        !matches!(
            self,
            Self::FirstValue | Self::LastValue | Self::NthValue | Self::RatioToReport
        )
    }

    /// Whether the result is a share of a whole.
    pub fn is_fraction(self) -> bool {
        matches!(
            self,
            Self::PercentRank | Self::CumeDist | Self::RatioToReport
        )
    }

    /// The result type, given the type of the first argument.
    pub fn data_type(self, first: Option<DataType>) -> DataType {
        match self {
            Self::RowNumber | Self::Rank | Self::DenseRank | Self::Ntile => DataType::Int64,
            Self::PercentRank | Self::CumeDist | Self::RatioToReport => DataType::Float64,
            Self::Lag | Self::Lead | Self::FirstValue | Self::LastValue | Self::NthValue => {
                first.unwrap_or(DataType::Int64)
            }
        }
    }

    pub fn func(self) -> WindowFunc {
        match self {
            Self::RowNumber => WindowFunc::RowNumber,
            Self::Rank => WindowFunc::Rank,
            Self::DenseRank => WindowFunc::DenseRank,
            Self::PercentRank => WindowFunc::PercentRank,
            Self::CumeDist => WindowFunc::CumeDist,
            Self::Ntile => WindowFunc::Ntile,
            Self::Lag => WindowFunc::Lag,
            Self::Lead => WindowFunc::Lead,
            Self::FirstValue => WindowFunc::FirstValue,
            Self::LastValue => WindowFunc::LastValue,
            Self::NthValue => WindowFunc::NthValue,
            Self::RatioToReport => WindowFunc::RatioToReport,
        }
    }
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
    pub fn effects(self) -> Effects {
        let pure = Effects {
            reads_clock: false,
            draws_entropy: false,
            can_fail: false,
        };
        match self {
            Self::Scalar(func) => func.effects(),
            Self::StatementTimestamp => Effects {
                reads_clock: true,
                ..pure
            },
            Self::Nvl2 | Self::If | Self::Window(_) => pure,
            // Summation can overflow.
            Self::Aggregate(_) => Effects {
                can_fail: true,
                ..pure
            },
        }
    }

    pub fn determinism(self) -> Determinism {
        let effects = self.effects();
        if effects.draws_entropy {
            Determinism::Volatile
        } else if effects.reads_clock {
            Determinism::StatementStable
        } else {
            Determinism::Deterministic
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

    pub const fn window(kind: WindowKind) -> Self {
        // Arity is a property of the operation, the same in every frontend.
        let (min_args, max_args) = match kind {
            WindowKind::RowNumber
            | WindowKind::Rank
            | WindowKind::DenseRank
            | WindowKind::PercentRank
            | WindowKind::CumeDist => (0, 0),
            WindowKind::Ntile
            | WindowKind::FirstValue
            | WindowKind::LastValue
            | WindowKind::RatioToReport => (1, 1),
            WindowKind::Lag | WindowKind::Lead => (1, 3),
            WindowKind::NthValue => (2, 2),
        };
        Self::new(Builtin::Window(kind), min_args, max_args)
    }

    pub fn signature(&self) -> Signature {
        Signature {
            params: match self.kind {
                Builtin::Scalar(func) => func.parameters(),
                Builtin::StatementTimestamp => &[],
                Builtin::Nvl2 | Builtin::If | Builtin::Aggregate(_) | Builtin::Window(_) => {
                    &[ParamClass::Any]
                }
            },
            min_args: self.min_args,
            max_args: self.max_args,
        }
    }
}

/// Spellings every frontend shares with the same meaning.
pub fn common_builtin(name: &str) -> Option<BuiltinDef> {
    let scalar = BuiltinDef::scalar;
    let window = |kind| Some(BuiltinDef::window(kind));
    let aggregate = |func, min| Some(BuiltinDef::new(Builtin::Aggregate(func), min, 1));
    match name {
        // `COUNT(*)` takes no argument.
        "COUNT" => aggregate(AggregateFunc::Count, 0),
        "SUM" => aggregate(AggregateFunc::Sum, 1),
        "MIN" => aggregate(AggregateFunc::Min, 1),
        "MAX" => aggregate(AggregateFunc::Max, 1),
        "AVG" => aggregate(AggregateFunc::Avg, 1),
        "ROW_NUMBER" => window(WindowKind::RowNumber),
        "RANK" => window(WindowKind::Rank),
        "DENSE_RANK" => window(WindowKind::DenseRank),
        "PERCENT_RANK" => window(WindowKind::PercentRank),
        "CUME_DIST" => window(WindowKind::CumeDist),
        "NTILE" => window(WindowKind::Ntile),
        "LAG" => window(WindowKind::Lag),
        "LEAD" => window(WindowKind::Lead),
        "FIRST_VALUE" => window(WindowKind::FirstValue),
        "LAST_VALUE" => window(WindowKind::LastValue),
        "NTH_VALUE" => window(WindowKind::NthValue),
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

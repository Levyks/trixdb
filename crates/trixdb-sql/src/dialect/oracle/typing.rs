//! Implicit conversion. Oracle's operators and functions take operands of one
//! type and convert the others with the session's formats; this decides the
//! conversions when an expression is bound, so evaluation never guesses.

use trixdb_syntax::ast::Expr;
use trixdb_compiler_port::BindConfig;
use trixdb_core::{DataType, DbError, Row, TextKind, TextType, Value};
use crate::frontend::lower::{LowerHost, SessionValue, string_literal};
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef, OracleFunc, ScalarFunc};
use trixdb_ir::{BinaryOp, Scope};

/// The families conversion tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// An untyped NULL, or a bind whose type only its value tells.
    Unknown,
    Text,
    Number,
    /// `BINARY_FLOAT` and `BINARY_DOUBLE`.
    Binary,
    Date,
    Timestamp,
    Zoned,
    YearMonth,
    DaySecond,
    Raw,
    Other,
}

impl Kind {
    fn is_numeric(self) -> bool {
        matches!(self, Self::Number | Self::Binary)
    }

    pub(crate) fn is_datetime(self) -> bool {
        matches!(self, Self::Date | Self::Timestamp | Self::Zoned)
    }

    /// Whether values of both compare without a conversion.
    fn compares_with(self, other: Self) -> bool {
        self == other
            || self == Self::Unknown
            || other == Self::Unknown
            || self.is_numeric() && other.is_numeric()
            || self.is_datetime() && other.is_datetime()
    }

    fn name(self) -> &'static str {
        match self {
            Self::Unknown | Self::Text => "CHAR",
            Self::Number => "NUMBER",
            Self::Binary => "BINARY_DOUBLE",
            Self::Date => "DATE",
            Self::Timestamp => "TIMESTAMP",
            Self::Zoned => "TIMESTAMP WITH TIME ZONE",
            Self::YearMonth => "INTERVAL YEAR TO MONTH",
            Self::DaySecond => "INTERVAL DAY TO SECOND",
            Self::Raw => "BINARY",
            Self::Other => "an unsupported type",
        }
    }
}

pub(crate) fn kind(expr: &BoundExpr) -> Kind {
    kind_of(expr.as_ref())
}

fn kind_of(expr: ExprRef<'_>) -> Kind {
    match expr.node() {
        ExprKind::Literal(Value::Null) => return Kind::Unknown,
        ExprKind::BindSlot { data_type, .. }
            if *data_type == (DataType::Varchar { max_len: None }) =>
        {
            return Kind::Unknown;
        }
        _ => {}
    }
    match expr.data_type() {
        data_type if data_type.is_text() => Kind::Text,
        DataType::RowId { .. } | DataType::Json | DataType::Enum { .. } => Kind::Text,
        data_type if data_type.is_float() => Kind::Binary,
        data_type if data_type.is_numeric() => Kind::Number,
        DataType::Date | DataType::DateOnly => Kind::Date,
        DataType::Timestamp { .. } | DataType::TimestampLtz { .. } => Kind::Timestamp,
        DataType::TimestampTz { .. } => Kind::Zoned,
        DataType::IntervalYm { .. } => Kind::YearMonth,
        DataType::IntervalDs { .. } => Kind::DaySecond,
        data_type if data_type.is_binary() => Kind::Raw,
        _ => Kind::Other,
    }
}

/// The text type a fixed-length Oracle expression is described with.
fn char_text(kind: TextKind, len: Option<u32>) -> DataType {
    DataType::Text(TextType::new(kind, len, false))
}

fn fixed_kind(ty: &DataType) -> Option<TextKind> {
    match ty {
        DataType::Text(text) if matches!(text.kind, TextKind::Char | TextKind::Nchar) => {
            Some(text.kind)
        }
        _ => None,
    }
}

fn fixed_len(ty: &DataType) -> Option<u32> {
    match ty {
        DataType::Text(text) => text.max_len,
        _ => None,
    }
}

fn is_null_literal(expr: ExprRef<'_>) -> bool {
    matches!(expr.node(), ExprKind::Literal(Value::Null))
}

/// Combine result types of alternatives: all fixed CHAR/NCHAR of one kind stay
/// fixed with the widest length, any variable text makes the result variable.
fn combine_text(types: &[DataType], concat: bool) -> Option<DataType> {
    let mut kind: Option<TextKind> = None;
    let mut len: Option<u32> = Some(0);
    let mut seen = false;
    for ty in types {
        let this = fixed_kind(ty)?;
        seen = true;
        match kind {
            Some(previous) if previous != this => return None,
            None => kind = Some(this),
            _ => {}
        }
        len = match (len, fixed_len(ty)) {
            (Some(a), Some(b)) if concat => Some(a.saturating_add(b)),
            (Some(a), Some(b)) => Some(a.max(b)),
            _ => None,
        };
    }
    seen.then(|| char_text(kind.unwrap_or(TextKind::Char), len))
}

/// The type of a choice among alternatives (CASE, COALESCE, NULLIF): fixed
/// text of one kind and one length stays that CHAR(n); alternatives of
/// different lengths, or any variable text, describe as VARCHAR2. NULL
/// alternatives do not count. Oracle 11g and 23 agree.
fn uniform_fixed<'a>(
    alternatives: impl Iterator<Item = ExprRef<'a>>,
    default: DataType,
) -> DataType {
    let mut chosen: Option<DataType> = None;
    for alternative in alternatives.filter(|alternative| !is_null_literal(*alternative)) {
        let ty = result_type_ref(alternative);
        if fixed_kind(&ty).is_none() {
            return default;
        }
        match &chosen {
            Some(previous) if *previous != ty => return default,
            Some(_) => {}
            None => chosen = Some(ty),
        }
    }
    chosen.unwrap_or(default)
}

fn result_type_ref(expr: ExprRef<'_>) -> DataType {
    let default = expr.data_type();
    match expr.node() {
        // A literal is CHAR sized in bytes of the database character set
        // (AL32UTF8): drivers trim fixed text to the described length, so a
        // character count would cut a multibyte literal short.
        ExprKind::Literal(Value::Varchar(text)) => {
            let len = u32::try_from(text.len()).unwrap_or(u32::MAX);
            DataType::Text(TextType::new(TextKind::Char, Some(len), true))
        }
        ExprKind::Cast { data_type, .. } => data_type.clone(),
        ExprKind::Binary {
            left,
            op: BinaryOp::StringConcat,
            right,
        } => {
            let types = [result_type_ref(left), result_type_ref(right)];
            combine_text(&types, true).unwrap_or(default)
        }
        ExprKind::Scalar { func, args } => match func {
            ScalarFunc::Upper | ScalarFunc::Lower | ScalarFunc::Reverse => {
                let Some(first) = args.first() else {
                    return default;
                };
                let ty = result_type_ref(first);
                if fixed_kind(&ty).is_some() {
                    ty
                } else {
                    default
                }
            }
            // CONCAT of fixed text stays fixed; a NULL argument is VARCHAR2
            // text and makes the result variable.
            ScalarFunc::Concat(_) => {
                let types: Vec<DataType> = args
                    .iter()
                    .map(|arg| {
                        if is_null_literal(arg) {
                            DataType::Varchar { max_len: None }
                        } else {
                            result_type_ref(arg)
                        }
                    })
                    .collect();
                combine_text(&types, true).unwrap_or(default)
            }
            ScalarFunc::Coalesce | ScalarFunc::NullIf => uniform_fixed(args.iter(), default),
            _ => default,
        },
        ExprKind::Case {
            conditions,
            else_result,
            ..
        } => uniform_fixed(
            conditions
                .iter()
                .map(|(_, result)| result)
                .chain(else_result),
            default,
        ),
        ExprKind::Aggregate(spec) => {
            if matches!(
                spec.func,
                trixdb_ir::expr::AggregateFunc::Min | trixdb_ir::expr::AggregateFunc::Max
            ) && let Some(arg) = spec.arg.as_deref()
            {
                return result_type_ref(arg.as_ref());
            }
            default
        }
        _ => default,
    }
}

/// The Oracle result descriptor type of a projected expression: string
/// literals are fixed-length `CHAR`, and the string functions that preserve
/// their argument's fixed/character-set form keep it. Evaluation domains stay
/// the shared expression type.
pub fn result_type(expr: &BoundExpr) -> DataType {
    result_type_ref(expr.as_ref())
}

const DATE_FORMAT: &str = "YYYY-MM-DD HH24:MI:SS";
const TIMESTAMP_FORMAT: &str = "YYYY-MM-DD HH24:MI:SS.FF";
const TIMESTAMP_TZ_FORMAT: &str = "YYYY-MM-DD HH24:MI:SS.FF TZH:TZM";

/// The session's format for conversions between text and `kind`.
pub(crate) fn session_format<H: LowerHost + ?Sized>(host: &H, kind: Kind) -> BoundExpr {
    string_literal(match kind {
        Kind::Date => host.date_format().unwrap_or(DATE_FORMAT),
        Kind::Timestamp => host.timestamp_format().unwrap_or(TIMESTAMP_FORMAT),
        _ => host
            .parameter("NLS_TIMESTAMP_TZ_FORMAT")
            .unwrap_or(TIMESTAMP_TZ_FORMAT),
    })
}

/// The session's language settings in the form the conversions read, or NULL
/// where nothing was altered.
pub(crate) fn session_settings<H: LowerHost + ?Sized>(host: &H) -> BoundExpr {
    let mut text = String::new();
    for name in [
        "NLS_TERRITORY",
        "NLS_LANGUAGE",
        "NLS_DATE_LANGUAGE",
        "NLS_NUMERIC_CHARACTERS",
        "NLS_CURRENCY",
        "NLS_ISO_CURRENCY",
        "NLS_DUAL_CURRENCY",
    ] {
        if let Some(value) = host.altered_parameter(name) {
            text.push_str(&format!("{name}='{}' ", value.replace('\'', "''")));
        }
    }
    if text.is_empty() {
        null()
    } else {
        string_literal(text)
    }
}

fn null() -> BoundExpr {
    BoundExpr::literal(Value::Null)
}

fn oracle(func: OracleFunc, args: Vec<BoundExpr>) -> BoundExpr {
    BoundExpr::scalar(ScalarFunc::Oracle(func), args)
}

/// Evaluate a conversion of a literal now, so that a key comparison still sees
/// a constant. A conversion that fails is left to fail when it is executed.
fn settle(expr: BoundExpr) -> BoundExpr {
    let constant = matches!(
        expr.node(),
        ExprKind::Scalar { args, .. }
            if args.iter().all(|arg| matches!(arg.node(), ExprKind::Literal(_)))
    );
    if !constant {
        return expr;
    }
    match expr.eval(&Row::new(Vec::new())) {
        Ok(value @ Value::Varchar(_)) => BoundExpr::cast(
            BoundExpr::literal(value),
            DataType::Varchar { max_len: None },
        ),
        Ok(value) => BoundExpr::literal(value),
        Err(_) => expr,
    }
}

/// The conversion of a timestamp, which shows the fraction digits it declares.
pub(crate) fn timestamp_to_text(expr: &BoundExpr) -> OracleFunc {
    let digits = match expr.data_type() {
        DataType::Timestamp { precision }
        | DataType::TimestampTz { precision }
        | DataType::TimestampLtz { precision } => precision,
        _ => 9,
    };
    OracleFunc::TimestampToText { digits }
}

pub(crate) fn to_text<H: LowerHost + ?Sized>(host: &H, expr: BoundExpr) -> BoundExpr {
    let settings = || session_settings(host);
    match kind(&expr) {
        Kind::Number | Kind::Binary => {
            let single = expr.data_type() == DataType::Float32;
            settle(oracle(
                OracleFunc::NumberToText { single },
                vec![expr, null(), settings()],
            ))
        }
        Kind::Date => oracle(
            OracleFunc::DateToText,
            vec![expr, session_format(host, Kind::Date), settings()],
        ),
        kind @ (Kind::Timestamp | Kind::Zoned) => oracle(
            timestamp_to_text(&expr),
            vec![expr, session_format(host, kind), settings()],
        ),
        Kind::YearMonth | Kind::DaySecond => {
            let (lead, fraction) = match expr.data_type() {
                DataType::IntervalYm { precision } => (precision, 0),
                DataType::IntervalDs {
                    day_precision,
                    fraction_precision,
                } => (day_precision, fraction_precision),
                _ => (9, 9),
            };
            oracle(OracleFunc::IntervalToText { lead, fraction }, vec![expr])
        }
        Kind::Raw => oracle(OracleFunc::RawToHex, vec![expr]),
        Kind::Unknown | Kind::Text | Kind::Other => expr,
    }
}

pub(crate) fn to_number<H: LowerHost + ?Sized>(host: &H, expr: BoundExpr) -> BoundExpr {
    if kind(&expr) != Kind::Text {
        return expr;
    }
    settle(oracle(
        OracleFunc::ToNumber,
        vec![expr, null(), session_settings(host)],
    ))
}

/// `expr` as `wanted`. Only text converts to the other families implicitly.
fn to_kind<H: LowerHost + ?Sized>(host: &H, expr: BoundExpr, wanted: Kind) -> BoundExpr {
    if wanted == Kind::Text {
        return to_text(host, expr);
    }
    if kind(&expr) != Kind::Text {
        return expr;
    }
    let datetime = |func| {
        settle(oracle(
            func,
            vec![
                expr.clone(),
                session_format(host, wanted),
                session_settings(host),
            ],
        ))
    };
    match wanted {
        Kind::Number => to_number(host, expr),
        Kind::Binary => settle(oracle(
            OracleFunc::ToBinary { single: false },
            vec![expr, null(), session_settings(host)],
        )),
        Kind::Date => datetime(OracleFunc::ToDate),
        Kind::Timestamp => datetime(OracleFunc::ToTimestamp),
        Kind::Zoned => datetime(OracleFunc::ToTimestampTz),
        Kind::YearMonth => settle(oracle(OracleFunc::ToYmInterval, vec![expr])),
        Kind::DaySecond => settle(oracle(OracleFunc::ToDsInterval, vec![expr])),
        Kind::Raw => settle(oracle(OracleFunc::HexToRaw, vec![expr])),
        Kind::Unknown | Kind::Text | Kind::Other => expr,
    }
}

fn inconsistent(found: Kind, expected: Kind) -> DbError {
    DbError::TypeMismatch(format!(
        "inconsistent datatypes: expected {} got {}",
        expected.name(),
        found.name()
    ))
}

/// Convert the sides of a comparison to one family.
fn compared<H: LowerHost + ?Sized>(
    host: &H,
    left: BoundExpr,
    right: BoundExpr,
) -> Result<(BoundExpr, BoundExpr), DbError> {
    let (a, b) = (kind(&left), kind(&right));
    if a == Kind::Text && b == Kind::Text {
        let right = padded(&left, right);
        let left = padded(&right, left);
        return Ok((left, right));
    }
    if a.is_datetime() && b.is_datetime() {
        return Ok((constant(left), constant(right)));
    }
    if a.compares_with(b) || a == Kind::Other || b == Kind::Other {
        return Ok((left, right));
    }
    // Text takes the type of the other side, never the reverse.
    match (a, b) {
        (Kind::Text, wanted) => Ok((to_kind(host, left, wanted), right)),
        (wanted, Kind::Text) => Ok((left, to_kind(host, right, wanted))),
        _ => Err(inconsistent(b, a)),
    }
}

/// A datetime literal without the cast that describes its type. A comparison
/// reads the value alone, and planning looks for a constant to seek by or to
/// prune partitions with.
fn constant(expr: BoundExpr) -> BoundExpr {
    match expr.node() {
        ExprKind::Cast {
            expr: inner,
            data_type,
        } if data_type.is_temporal() => match inner.node() {
            ExprKind::Literal(Value::Timestamp(_) | Value::TimestampTz { .. }) => inner.to_expr(),
            _ => expr,
        },
        _ => expr,
    }
}

/// A text literal compared with a blank-padded column reads as `CHAR` too:
/// blanks at either end of it make no difference.
fn padded(column: &BoundExpr, literal: BoundExpr) -> BoundExpr {
    let (ExprKind::Column { data_type, .. }, ExprKind::Literal(Value::Varchar(text))) =
        (column.node(), literal.node())
    else {
        return literal;
    };
    match data_type {
        DataType::Text(declared) if declared.is_fixed() => {
            let trimmed = text.trim_end_matches(' ').to_string();
            string_literal(declared.pad(trimmed))
        }
        _ => literal,
    }
}

/// Results of which one is returned have to belong to one family.
fn same_family(results: &[&BoundExpr]) -> Result<(), DbError> {
    let mut kinds = results
        .iter()
        .map(|result| kind(result))
        .filter(|kind| !matches!(kind, Kind::Unknown | Kind::Other));
    let Some(first) = kinds.next() else {
        return Ok(());
    };
    match kinds.find(|kind| !first.compares_with(*kind)) {
        Some(other) => Err(inconsistent(other, first)),
        None => Ok(()),
    }
}

fn arithmetic_operand<H: LowerHost + ?Sized>(
    host: &H,
    expr: BoundExpr,
) -> Result<BoundExpr, DbError> {
    match kind(&expr) {
        Kind::Raw => Err(inconsistent(Kind::Raw, Kind::Number)),
        _ => Ok(to_number(host, expr)),
    }
}

/// Finish conversions on a bound expression after an execution has replaced
/// its bind placeholders with values. The expression was completed once at
/// bind time while those placeholders carried unknown types; the values now
/// decide their families and fixed-length character padding.
pub fn complete_runtime(config: &dyn BindConfig, expr: BoundExpr) -> Result<BoundExpr, DbError> {
    complete_tree(&RuntimeHost(config), expr)
}

fn complete_tree<H: LowerHost + ?Sized>(host: &H, expr: BoundExpr) -> Result<BoundExpr, DbError> {
    // Most executions bind values their slots already expect: nothing then
    // converts, and finding that out copies nothing.
    if completes_unchanged(expr.as_ref()) {
        // Every debug build checks the shortcut against the conversion it
        // skips.
        #[cfg(debug_assertions)]
        {
            let full = rebuild_completed(host, &expr);
            assert!(
                full.as_ref().is_ok_and(|full| *full == expr),
                "completion skipped a change: {full:?}"
            );
        }
        return Ok(expr);
    }
    rebuild_completed(host, &expr)
}

fn rebuild_completed<H: LowerHost + ?Sized>(
    host: &H,
    expr: &BoundExpr,
) -> Result<BoundExpr, DbError> {
    let rebuilt =
        trixdb_ir::expr::map_bound_children(expr, |child| complete_tree(host, child.to_expr()))?;
    complete(host, rebuilt)
}

/// Whether [`complete_tree`] would return `expr` as it is. Each test mirrors
/// the conversion it stands for, and answers no for anything that converts or
/// raises, which the rebuilding path then does.
fn completes_unchanged(expr: ExprRef<'_>) -> bool {
    expr.try_for_each_child(|child| completes_unchanged(child).then_some(()).ok_or(()))
        .is_ok()
        && node_unchanged(expr)
}

/// [`complete`] of this node leaves it as it is.
fn node_unchanged(expr: ExprRef<'_>) -> bool {
    match expr.node() {
        ExprKind::Binary { left, op, right } => match op {
            op if op.is_comparison() => compares_unchanged(left, right),
            BinaryOp::StringConcat => text_unchanged(left) && text_unchanged(right),
            // Mixed interval families raise.
            BinaryOp::Plus | BinaryOp::Minus
                if matches!(
                    (kind_of(left), kind_of(right)),
                    (Kind::YearMonth, Kind::DaySecond) | (Kind::DaySecond, Kind::YearMonth)
                ) =>
            {
                false
            }
            BinaryOp::Plus
            | BinaryOp::Minus
            | BinaryOp::Multiply
            | BinaryOp::Divide
            | BinaryOp::Modulo => arithmetic_unchanged(left) && arithmetic_unchanged(right),
            _ => true,
        },
        ExprKind::Between {
            expr: value,
            low,
            high,
            ..
        } => compares_unchanged(value, low) && compares_unchanged(value, high),
        ExprKind::InList {
            expr: value, list, ..
        } => list.iter().all(|item| compares_unchanged(value, item)),
        ExprKind::Like {
            expr: value,
            pattern,
            ..
        } => text_unchanged(value) && text_unchanged(pattern),
        ExprKind::Case {
            conditions,
            else_result,
            ..
        } => one_family(
            conditions
                .iter()
                .map(|(_, result)| result)
                .chain(else_result),
        ),
        ExprKind::Scalar { func, args } => match func {
            ScalarFunc::Nvl => {
                let wanted = kind_of(args.at(0));
                matches!(wanted, Kind::Unknown | Kind::Other) || kind_unchanged(args.at(1), wanted)
            }
            ScalarFunc::Coalesce | ScalarFunc::NullIf => one_family(args.iter()),
            ScalarFunc::Greatest(_) | ScalarFunc::Least(_) => {
                let wanted = kind_of(args.at(0));
                matches!(wanted, Kind::Unknown | Kind::Other)
                    || args.iter().all(|arg| kind_unchanged(arg, wanted))
            }
            _ => true,
        },
        ExprKind::Unary {
            op: trixdb_ir::UnaryOp::Minus,
            expr: operand,
        } => !matches!(
            kind_of(operand),
            Kind::Text
                | Kind::YearMonth
                | Kind::DaySecond
                | Kind::Date
                | Kind::Timestamp
                | Kind::Zoned
        ),
        _ => true,
    }
}

/// [`compared`] leaves both sides as they are.
fn compares_unchanged(left: ExprRef<'_>, right: ExprRef<'_>) -> bool {
    let (a, b) = (kind_of(left), kind_of(right));
    if a == Kind::Text && b == Kind::Text {
        return !pads(left, right) && !pads(right, left);
    }
    if a.is_datetime() && b.is_datetime() {
        return !casts_constant(left) && !casts_constant(right);
    }
    a.compares_with(b) || a == Kind::Other || b == Kind::Other
}

/// [`padded`] may respell `literal`.
fn pads(column: ExprRef<'_>, literal: ExprRef<'_>) -> bool {
    matches!(
        (column.node(), literal.node()),
        (
            ExprKind::Column {
                data_type: DataType::Text(declared),
                ..
            },
            ExprKind::Literal(Value::Varchar(_)),
        ) if declared.is_fixed()
    )
}

/// [`constant`] unwraps `expr`.
fn casts_constant(expr: ExprRef<'_>) -> bool {
    matches!(
        expr.node(),
        ExprKind::Cast { expr: inner, data_type }
            if data_type.is_temporal()
                && matches!(
                    inner.node(),
                    ExprKind::Literal(Value::Timestamp(_) | Value::TimestampTz { .. })
                )
    )
}

/// [`to_text`] leaves `expr` as it is.
fn text_unchanged(expr: ExprRef<'_>) -> bool {
    matches!(kind_of(expr), Kind::Unknown | Kind::Text | Kind::Other)
}

/// [`arithmetic_operand`] leaves `expr` as it is and raises nothing.
fn arithmetic_unchanged(expr: ExprRef<'_>) -> bool {
    !matches!(kind_of(expr), Kind::Raw | Kind::Text)
}

/// [`to_kind`] leaves `expr` as it is.
fn kind_unchanged(expr: ExprRef<'_>, wanted: Kind) -> bool {
    if wanted == Kind::Text {
        return text_unchanged(expr);
    }
    kind_of(expr) != Kind::Text || matches!(wanted, Kind::Unknown | Kind::Other)
}

/// [`same_family`] accepts these results.
fn one_family<'a>(results: impl Iterator<Item = ExprRef<'a>>) -> bool {
    let mut kinds = results
        .map(kind_of)
        .filter(|kind| !matches!(kind, Kind::Unknown | Kind::Other));
    let Some(first) = kinds.next() else {
        return true;
    };
    kinds.all(|kind| first.compares_with(kind))
}

/// Session settings read while completing an expression at execution time.
struct RuntimeHost<'a>(&'a dyn BindConfig);

impl LowerHost for RuntimeHost<'_> {
    fn bind(&mut self, _expr: &Expr, _scope: &Scope) -> Result<BoundExpr, DbError> {
        Err(DbError::Internal(
            "runtime completion cannot bind a new expression".into(),
        ))
    }

    fn session_value(&mut self, _value: SessionValue) -> BoundExpr {
        BoundExpr::literal(Value::Null)
    }

    fn strict_vendor(&self) -> bool {
        self.0.strict_vendor()
    }

    fn user_name(&self) -> &str {
        self.0.user()
    }

    fn schema_name(&self) -> &str {
        self.0.schema()
    }

    fn selected_schema(&self) -> Option<&str> {
        self.0.selected_schema()
    }

    fn defining(&self) -> bool {
        false
    }

    fn baked_instant(&mut self) -> i64 {
        0
    }

    fn mark_unreusable(&mut self) {}

    fn system_variable(&mut self, name: &str) -> Result<Value, DbError> {
        self.0.system_variable(name)
    }

    fn mysql(&self) -> &trixdb_ir::mysql::Settings {
        self.0.mysql()
    }

    fn user_variables(&self) -> &trixdb_ir::mysql::UserVariables {
        self.0.user_variables()
    }

    fn full_text(
        &mut self,
        _mode: trixdb_ir::mysql::MatchMode,
        _args: Vec<BoundExpr>,
        _scope: &Scope,
    ) -> Result<BoundExpr, DbError> {
        Err(DbError::Internal(
            "runtime completion does not evaluate full-text calls".into(),
        ))
    }

    fn prior(&mut self, _inner: &Expr) -> Result<BoundExpr, DbError> {
        Err(DbError::Internal(
            "runtime completion does not bind PRIOR".into(),
        ))
    }

    fn hierarchy_column(&self, _written: &Expr, _scope: &Scope) -> Result<BoundExpr, DbError> {
        Err(DbError::Internal(
            "runtime completion does not resolve hierarchy columns".into(),
        ))
    }

    fn date_format(&self) -> Option<&str> {
        self.0.date_format()
    }

    fn timestamp_format(&self) -> Option<&str> {
        self.0.timestamp_format()
    }

    fn parameter(&self, name: &str) -> Option<&str> {
        self.0.display_parameter(name)
    }

    fn altered_parameter(&self, name: &str) -> Option<&str> {
        self.0.display_params().get(name).map(String::as_str)
    }

    fn release(&self) -> trixdb_core::Release {
        self.0.release()
    }

    fn time_zone(&self) -> String {
        match self.0.time_zone_region() {
            Some(region) => region.to_string(),
            None => {
                let minutes = self.0.time_zone_minutes();
                let sign = if minutes < 0 { '-' } else { '+' };
                let minutes = minutes.unsigned_abs();
                format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
            }
        }
    }
}

/// The node `expr` with its operands converted.
pub fn complete<H: LowerHost + ?Sized>(host: &H, expr: BoundExpr) -> Result<BoundExpr, DbError> {
    Ok(match expr.node() {
        ExprKind::Binary { left, op, right } => {
            let (left, right) = (left.to_expr(), right.to_expr());
            let op = *op;
            let (left, right) = match op {
                op if op.is_comparison() => compared(host, left, right)?,
                BinaryOp::StringConcat => (to_text(host, left), to_text(host, right)),
                BinaryOp::Plus | BinaryOp::Minus
                    if matches!(
                        (kind(&left), kind(&right)),
                        (Kind::YearMonth, Kind::DaySecond) | (Kind::DaySecond, Kind::YearMonth)
                    ) =>
                {
                    return Err(crate::dialect::oracle::raise::mixed_intervals());
                }
                BinaryOp::Plus
                | BinaryOp::Minus
                | BinaryOp::Multiply
                | BinaryOp::Divide
                | BinaryOp::Modulo => (
                    arithmetic_operand(host, left)?,
                    arithmetic_operand(host, right)?,
                ),
                _ => return Ok(expr),
            };
            BoundExpr::binary(left, op, right)
        }
        ExprKind::Between {
            expr: value,
            negated,
            low,
            high,
        } => {
            let negated = *negated;
            let (value, low) = compared(host, value.to_expr(), low.to_expr())?;
            let (value, high) = compared(host, value, high.to_expr())?;
            BoundExpr::between(value, negated, low, high)
        }
        ExprKind::InList {
            expr: value,
            list,
            negated,
        } => {
            let negated = *negated;
            let mut value = value.to_expr();
            let mut items = Vec::with_capacity(list.len());
            for item in list {
                let (converted, item) = compared(host, value, item.to_expr())?;
                value = converted;
                items.push(item);
            }
            BoundExpr::in_list(value, items, negated)
        }
        ExprKind::Like {
            expr: value,
            negated,
            pattern,
            case_insensitive,
            escape_char,
        } => BoundExpr::like(
            to_text(host, value.to_expr()),
            *negated,
            to_text(host, pattern.to_expr()),
            *case_insensitive,
            *escape_char,
        ),
        ExprKind::Case {
            conditions,
            else_result,
            ..
        } => {
            let mut results: Vec<BoundExpr> = conditions
                .iter()
                .map(|(_, result)| result.to_expr())
                .collect();
            results.extend(else_result.map(|result| result.to_expr()));
            same_family(&results.iter().collect::<Vec<_>>())?;
            expr
        }
        ExprKind::Scalar { func, args } => match func {
            ScalarFunc::Nvl => {
                let mut args = args.to_vec();
                let wanted = kind(&args[0]);
                let second = args.remove(1);
                if !matches!(wanted, Kind::Unknown | Kind::Other) {
                    args.push(to_kind(host, second, wanted));
                } else {
                    args.push(second);
                }
                BoundExpr::scalar(ScalarFunc::Nvl, args)
            }
            ScalarFunc::Coalesce | ScalarFunc::NullIf => {
                let args = args.to_vec();
                same_family(&args.iter().collect::<Vec<_>>())?;
                expr
            }
            ScalarFunc::Greatest(_) | ScalarFunc::Least(_) => {
                let func = *func;
                let args = args.to_vec();
                let wanted = kind(&args[0]);
                let args = args
                    .into_iter()
                    .map(|arg| match wanted {
                        Kind::Unknown | Kind::Other => arg,
                        wanted => to_kind(host, arg, wanted),
                    })
                    .collect();
                BoundExpr::scalar(func, args)
            }
            _ => expr,
        },
        ExprKind::Unary {
            op: trixdb_ir::UnaryOp::Minus,
            expr: operand,
        } => {
            let operand = operand.to_expr();
            match kind(&operand) {
                Kind::Text => BoundExpr::unary(trixdb_ir::UnaryOp::Minus, to_number(host, operand)),
                found @ (Kind::YearMonth
                | Kind::DaySecond
                | Kind::Date
                | Kind::Timestamp
                | Kind::Zoned) => return Err(inconsistent(found, Kind::Number)),
                _ => expr,
            }
        }
        _ => expr,
    })
}

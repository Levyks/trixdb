//! The syntax tree of both dialects.
//!
//! A node exists for what TrixDB's binders read; there are no fields for other
//! products' SQL. Text a definition stores or a result column is headed by is
//! kept as a [`Span`] of the statement or as the written text itself, so
//! nothing is printed from the tree and searched for in the statement again.

use smallvec::SmallVec;
use smol_str::SmolStr;
use trixdb_core::ConstraintState;

/// The bytes of the statement a node was read from. Empty for a node made
/// elsewhere.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn text(self, sql: &str) -> &str {
        &sql[self.start as usize..self.end as usize]
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }
}

/// A name as written, without its quotes. Two are equal whatever their place.
#[derive(Debug, Clone)]
pub struct Ident {
    pub value: SmolStr,
    pub quote_style: Option<char>,
    /// Where the name starts in the statement, or [`Ident::UNPLACED`].
    pub start: u32,
}

impl PartialEq for Ident {
    fn eq(&self, other: &Self) -> bool {
        self.quote_style == other.quote_style && self.value == other.value
    }
}

impl Eq for Ident {}

impl std::hash::Hash for Ident {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.value.hash(state);
        self.quote_style.hash(state);
    }
}

impl Ident {
    /// The place of a name no text holds.
    pub const UNPLACED: u32 = u32::MAX;

    pub fn new(value: impl Into<SmolStr>) -> Self {
        Self {
            value: value.into(),
            quote_style: None,
            start: Self::UNPLACED,
        }
    }

    pub fn with_quote(quote: char, value: impl Into<SmolStr>) -> Self {
        Self {
            quote_style: Some(quote),
            ..Self::new(value)
        }
    }

    /// Whether this is the unquoted word `word`.
    pub fn is_word(&self, word: &str) -> bool {
        self.quote_style.is_none() && self.value.eq_ignore_ascii_case(word)
    }
}

impl From<&str> for Ident {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

/// A name with its qualifiers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ObjectName(pub SmallVec<[Ident; 1]>);

impl ObjectName {
    /// The unqualified name.
    pub fn last(&self) -> &Ident {
        self.0.last().expect("a name has a part")
    }

    /// Whether this is the unquoted, unqualified word `word`.
    pub fn is_word(&self, word: &str) -> bool {
        matches!(self.0.as_slice(), [name] if name.is_word(word))
    }
}

impl From<Vec<Ident>> for ObjectName {
    fn from(parts: Vec<Ident>) -> Self {
        Self(SmallVec::from_vec(parts))
    }
}

impl From<Ident> for ObjectName {
    fn from(name: Ident) -> Self {
        Self(SmallVec::from_buf([name]))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Value {
    /// Digits as written.
    Number(SmolStr),
    /// A character literal in any of its spellings, decoded.
    String(SmolStr),
    /// `N'...'`, `Nq'...'` and `u'...'`.
    National(SmolStr),
    /// The digits of `x'...'` and `0x...`.
    Hex(SmolStr),
    /// The digits of `b'...'` and `0b...`.
    Bits(SmolStr),
    Boolean(bool),
    Null,
    /// The n-th bind parameter of the statement, counted from zero.
    Bind(u32),
}

impl Value {
    /// The text of a character literal.
    pub fn as_string(&self) -> Option<&SmolStr> {
        match self {
            Value::String(text) | Value::National(text) => Some(text),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Expr {
    Identifier(Ident),
    CompoundIdentifier(Vec<Ident>),
    Value(Value),
    /// `(expr)`
    Nested(Box<Expr>),
    /// `(a, b)` and `ROW(a, b)`
    Tuple(Vec<Expr>),
    UnaryOp {
        op: UnaryOperator,
        expr: Box<Expr>,
    },
    BinaryOp {
        left: Box<Expr>,
        op: BinaryOperator,
        right: Box<Expr>,
    },
    IsNull(Box<Expr>),
    IsNotNull(Box<Expr>),
    IsTrue(Box<Expr>),
    IsNotTrue(Box<Expr>),
    IsFalse(Box<Expr>),
    IsNotFalse(Box<Expr>),
    IsUnknown(Box<Expr>),
    IsNotUnknown(Box<Expr>),
    InList {
        expr: Box<Expr>,
        list: Vec<Expr>,
        negated: bool,
    },
    InSubquery {
        expr: Box<Expr>,
        subquery: Box<Query>,
        negated: bool,
    },
    Between {
        expr: Box<Expr>,
        negated: bool,
        low: Box<Expr>,
        high: Box<Expr>,
    },
    Like {
        negated: bool,
        /// `ILIKE`
        fold: bool,
        expr: Box<Expr>,
        pattern: Box<Expr>,
        escape: Option<Box<Expr>>,
    },
    /// `REGEXP` and `RLIKE`
    RLike {
        negated: bool,
        expr: Box<Expr>,
        pattern: Box<Expr>,
    },
    /// `left op ANY|SOME|ALL (right)`
    Quantified {
        left: Box<Expr>,
        op: BinaryOperator,
        all: bool,
        /// A subquery, or the tuple of a list.
        right: Box<Expr>,
    },
    Exists {
        subquery: Box<Query>,
        negated: bool,
    },
    Subquery(Box<Query>),
    Case {
        operand: Option<Box<Expr>>,
        conditions: Vec<CaseWhen>,
        else_result: Option<Box<Expr>>,
    },
    Cast {
        expr: Box<Expr>,
        data_type: Box<DataType>,
        /// MySQL `CAST(... AS type ARRAY)`
        array: bool,
    },
    /// `DATE '...'` and its kin.
    TypedString {
        kind: TemporalKind,
        value: Value,
    },
    Interval(Box<Interval>),
    AtTimeZone {
        timestamp: Box<Expr>,
        /// `None` for `AT LOCAL`.
        time_zone: Option<Box<Expr>>,
    },
    Extract {
        field: DateTimeField,
        expr: Box<Expr>,
    },
    Position {
        expr: Box<Expr>,
        r#in: Box<Expr>,
    },
    Trim {
        side: Option<TrimSide>,
        what: Option<Box<Expr>>,
        expr: Box<Expr>,
    },
    Collate {
        expr: Box<Expr>,
        collation: ObjectName,
    },
    Function(Box<Function>),
    Rollup(Vec<Vec<Expr>>),
    Cube(Vec<Vec<Expr>>),
    GroupingSets(Vec<Vec<Expr>>),
    /// `column(+)`
    OuterJoin(Box<Expr>),
    /// `PRIOR expr`
    Prior(Box<Expr>),
    /// `CONNECT_BY_ROOT expr`
    ConnectByRoot(Box<Expr>),
    /// What only MySQL spells.
    MySql(Box<MySqlExpr>),
}

/// The calls and operators of MySQL that are not made of plain arguments.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MySqlExpr {
    /// A value that stands as a condition. The parser never makes one.
    Truth(Expr),
    /// The function `INTERVAL(n, a, b, ...)`
    IntervalIndex(Vec<Expr>),
    TimestampAdd {
        unit: DateTimeField,
        amount: Expr,
        instant: Expr,
    },
    TimestampDiff {
        unit: DateTimeField,
        from: Expr,
        to: Expr,
    },
    GetFormat {
        kind: Ident,
        style: Expr,
    },
    /// `_charset'text'`
    Introduced {
        charset: SmolStr,
        value: Value,
    },
    ConvertUsing {
        expr: Expr,
        charset: SmolStr,
    },
    Char {
        args: Vec<Expr>,
        charset: Option<SmolStr>,
    },
    WeightString {
        expr: Expr,
        /// `AS CHAR(n)`, or with the flag `AS BINARY(n)`
        cut: Option<(u64, bool)>,
    },
    JsonValue {
        document: Expr,
        path: Expr,
        on_empty: JsonFallback,
        on_error: JsonFallback,
    },
    Match {
        columns: Vec<Expr>,
        query: Expr,
        mode: MatchMode,
    },
    MemberOf {
        value: Expr,
        array: Expr,
    },
    SoundsLike {
        left: Expr,
        right: Expr,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum JsonFallback {
    #[default]
    Null,
    Error,
    Default(Expr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MatchMode {
    Natural,
    Boolean,
    Expansion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnaryOperator {
    Plus,
    Minus,
    Not,
    BitwiseNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinaryOperator {
    Plus,
    Minus,
    Multiply,
    Divide,
    Modulo,
    /// `DIV`
    IntegerDivide,
    /// `||`, whatever the session's modes make of it.
    StringConcat,
    Gt,
    Lt,
    GtEq,
    LtEq,
    /// `<=>`
    Spaceship,
    Eq,
    NotEq,
    And,
    Or,
    Xor,
    BitwiseOr,
    BitwiseAnd,
    BitwiseXor,
    ShiftLeft,
    ShiftRight,
    /// `->`
    Arrow,
    /// `->>`
    LongArrow,
    /// `:=`
    Assignment,
}

impl BinaryOperator {
    pub fn is_comparison(self) -> bool {
        use BinaryOperator::*;
        matches!(self, Gt | Lt | GtEq | LtEq | Eq | NotEq)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CaseWhen {
    pub condition: Expr,
    pub result: Expr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TemporalKind {
    Date,
    Time,
    Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrimSide {
    Both,
    Leading,
    Trailing,
}

/// `INTERVAL value field [(precision)] [TO field [(precision)]]`
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Interval {
    pub value: Expr,
    pub leading_field: Option<DateTimeField>,
    pub leading_precision: Option<u64>,
    pub last_field: Option<DateTimeField>,
    pub fractional_seconds_precision: Option<u64>,
}

/// A part of an instant, or a span measured in them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DateTimeField {
    Microsecond,
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
    /// `DAY_HOUR`, `TIMEZONE_ABBR` and the other words, in upper case.
    Named(SmolStr),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Function {
    pub name: ObjectName,
    pub args: FunctionArguments,
    pub null_treatment: Option<NullTreatment>,
    pub over: Option<WindowType>,
    pub within_group: Vec<OrderByExpr>,
    /// `KEEP (DENSE_RANK FIRST|LAST ORDER BY ...)`
    pub keep: Option<Box<Keep>>,
}

impl Function {
    /// A plain call of `name`.
    pub fn call(name: impl Into<ObjectName>, args: Vec<Expr>) -> Self {
        Self {
            name: name.into(),
            args: FunctionArguments::List(FunctionArgumentList {
                args: args.into_iter().map(FunctionArg::Unnamed).collect(),
                ..Default::default()
            }),
            null_treatment: None,
            over: None,
            within_group: Vec::new(),
            keep: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Keep {
    pub last: bool,
    pub order_by: Vec<OrderByExpr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FunctionArguments {
    /// `CURRENT_DATE`, without parentheses.
    None,
    Subquery(Box<Query>),
    List(FunctionArgumentList),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct FunctionArgumentList {
    pub duplicate_treatment: Option<DuplicateTreatment>,
    pub args: Vec<FunctionArg>,
    pub clauses: Vec<FunctionArgumentClause>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DuplicateTreatment {
    Distinct,
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FunctionArg {
    Unnamed(Expr),
    /// `*`
    Wildcard,
    /// `t.*`
    QualifiedWildcard(ObjectName),
    /// `name => value`, and the members of `JSON_OBJECT`.
    Named {
        name: Expr,
        arg: Expr,
        operator: FunctionArgOperator,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FunctionArgOperator {
    /// `=>`
    RightArrow,
    /// `:`
    Colon,
    /// `VALUE`
    Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FunctionArgumentClause {
    OrderBy(Vec<OrderByExpr>),
    Separator(Value),
    OnOverflow(ListAggOnOverflow),
    /// Whether `ABSENT ON NULL` was written, not `NULL ON NULL`.
    JsonNull {
        absent: bool,
    },
    /// The clauses after the path of Oracle's JSON functions.
    Json(Box<JsonClauses>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ListAggOnOverflow {
    Error,
    Truncate {
        filler: Option<Expr>,
        with_count: bool,
    },
}

/// `RETURNING type`, the wrapper and the `ON` clauses of a JSON function.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct JsonClauses {
    pub returning: Option<DataType>,
    pub wrapper: Option<JsonWrapper>,
    pub on_empty: Option<JsonResponse>,
    pub on_error: Option<JsonResponse>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JsonWrapper {
    Without,
    Unconditional,
    Conditional,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum JsonResponse {
    Error,
    Null,
    True,
    False,
    /// `EMPTY` and `EMPTY ARRAY`
    EmptyArray,
    EmptyObject,
    Default(Expr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NullTreatment {
    IgnoreNulls,
    RespectNulls,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WindowType {
    WindowSpec(WindowSpec),
    NamedWindow(Ident),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct WindowSpec {
    pub window_name: Option<Ident>,
    pub partition_by: Vec<Expr>,
    pub order_by: Vec<OrderByExpr>,
    pub window_frame: Option<WindowFrame>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WindowFrame {
    pub units: WindowFrameUnits,
    pub start_bound: WindowFrameBound,
    pub end_bound: Option<WindowFrameBound>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowFrameUnits {
    Rows,
    Range,
    Groups,
}

/// `None` is `UNBOUNDED`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WindowFrameBound {
    CurrentRow,
    Preceding(Option<Box<Expr>>),
    Following(Option<Box<Expr>>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NamedWindowDefinition {
    pub name: Ident,
    pub window: WindowType,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Query {
    pub with: Option<With>,
    pub body: Box<SetExpr>,
    pub order_by: Option<OrderBy>,
    pub limit_clause: Option<LimitClause>,
    pub fetch: Option<Fetch>,
    pub locks: Vec<LockClause>,
}

/// An item no statement spelled.
impl From<Expr> for SelectItem {
    fn from(expr: Expr) -> Self {
        Self::UnnamedExpr {
            expr,
            text: SmolStr::default(),
        }
    }
}

impl From<SetExpr> for Query {
    fn from(body: SetExpr) -> Self {
        Self {
            with: None,
            body: Box::new(body),
            order_by: None,
            limit_clause: None,
            fetch: None,
            locks: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct With {
    pub recursive: bool,
    pub cte_tables: Vec<Cte>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Cte {
    pub alias: TableAlias,
    pub query: Box<Query>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SetExpr {
    Select(Box<Select>),
    /// `(query)`
    Query(Box<Query>),
    SetOperation {
        left: Box<SetExpr>,
        op: SetOperator,
        /// `ALL`
        all: bool,
        right: Box<SetExpr>,
    },
    Values(Values),
    /// `TABLE name`
    Table(ObjectName),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SetOperator {
    Union,
    /// `EXCEPT` and `MINUS`
    Except,
    Intersect,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Values {
    /// `VALUES ROW(...)`
    pub explicit_row: bool,
    pub rows: Vec<Vec<Expr>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Select {
    pub distinct: bool,
    pub projection: Vec<SelectItem>,
    pub into: Option<ObjectName>,
    pub from: Vec<TableWithJoins>,
    pub selection: Option<Expr>,
    pub connect_by: Vec<ConnectByKind>,
    pub group_by: GroupByExpr,
    pub having: Option<Expr>,
    pub named_window: Vec<NamedWindowDefinition>,
    pub qualify: Option<Expr>,
}

impl Default for Select {
    fn default() -> Self {
        Self {
            distinct: false,
            projection: Vec::new(),
            into: None,
            from: Vec::new(),
            selection: None,
            connect_by: Vec::new(),
            group_by: GroupByExpr::Expressions(Vec::new(), Vec::new()),
            having: None,
            named_window: Vec::new(),
            qualify: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SelectItem {
    /// An item without an alias, with its text as written: vendors head the
    /// column with it.
    UnnamedExpr {
        expr: Expr,
        text: SmolStr,
    },
    ExprWithAlias {
        expr: Expr,
        alias: Ident,
    },
    Wildcard,
    QualifiedWildcard(ObjectName),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ConnectByKind {
    ConnectBy {
        nocycle: bool,
        relationships: Vec<Expr>,
    },
    StartWith(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GroupByExpr {
    All(Vec<GroupByWithModifier>),
    Expressions(Vec<Expr>, Vec<GroupByWithModifier>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GroupByWithModifier {
    Rollup,
    Cube,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OrderBy {
    pub kind: OrderByKind,
    /// `ORDER SIBLINGS BY`
    pub siblings: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OrderByKind {
    All(OrderByOptions),
    Expressions(Vec<OrderByExpr>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OrderByExpr {
    pub expr: Expr,
    pub options: OrderByOptions,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct OrderByOptions {
    pub asc: Option<bool>,
    pub nulls_first: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LimitClause {
    LimitOffset {
        limit: Option<Expr>,
        offset: Option<Expr>,
    },
    /// `LIMIT offset, limit`
    OffsetCommaLimit { offset: Expr, limit: Expr },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Fetch {
    pub with_ties: bool,
    pub percent: bool,
    pub quantity: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LockClause {
    pub share: bool,
    pub of: Vec<ObjectName>,
    pub wait: LockWait,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum LockWait {
    #[default]
    Default,
    Nowait,
    SkipLocked,
    /// `WAIT seconds`
    Seconds(u64),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TableWithJoins {
    pub relation: TableFactor,
    pub joins: Vec<Join>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Join {
    pub relation: TableFactor,
    pub join_operator: JoinOperator,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum JoinOperator {
    Inner(JoinConstraint),
    LeftOuter(JoinConstraint),
    RightOuter(JoinConstraint),
    FullOuter(JoinConstraint),
    CrossJoin(JoinConstraint),
    StraightJoin(JoinConstraint),
    /// Never written: a planner's rewrite.
    LeftAnti(JoinConstraint),
    CrossApply,
    OuterApply,
}

impl JoinOperator {
    pub fn constraint(&self) -> Option<&JoinConstraint> {
        use JoinOperator::*;
        match self {
            Inner(on) | LeftOuter(on) | RightOuter(on) | FullOuter(on) | CrossJoin(on)
            | StraightJoin(on) | LeftAnti(on) => Some(on),
            CrossApply | OuterApply => None,
        }
    }

    pub fn constraint_mut(&mut self) -> Option<&mut JoinConstraint> {
        use JoinOperator::*;
        match self {
            Inner(on) | LeftOuter(on) | RightOuter(on) | FullOuter(on) | CrossJoin(on)
            | StraightJoin(on) | LeftAnti(on) => Some(on),
            CrossApply | OuterApply => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum JoinConstraint {
    On(Expr),
    Using(Vec<ObjectName>),
    Natural,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TableAlias {
    pub name: Ident,
    pub columns: Vec<Ident>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TableFactor {
    Table {
        name: ObjectName,
        alias: Option<TableAlias>,
        /// Set for a table function: `name(args)`.
        args: Option<Vec<FunctionArg>>,
        /// `PARTITION (p, ...)`
        partitions: Vec<Ident>,
        index_hints: Vec<IndexHint>,
    },
    Derived {
        lateral: bool,
        subquery: Box<Query>,
        alias: Option<TableAlias>,
    },
    /// `TABLE(expr)`, and `LATERAL function(...)`.
    TableFunction {
        lateral: bool,
        expr: Expr,
        alias: Option<TableAlias>,
    },
    /// `(a JOIN b ON ...)`
    NestedJoin {
        table_with_joins: Box<TableWithJoins>,
        alias: Option<TableAlias>,
    },
    Pivot(Box<Pivot>),
    Unpivot(Box<Unpivot>),
    JsonTable(Box<JsonTable>),
    XmlTable(Box<XmlTable>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndexHintKind {
    Use,
    Ignore,
    Force,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IndexHint {
    pub kind: IndexHintKind,
    pub indexes: Vec<Ident>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExprWithAlias {
    pub expr: Expr,
    pub alias: Option<Ident>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Pivot {
    pub table: TableFactor,
    pub aggregate_functions: Vec<ExprWithAlias>,
    pub value_column: Vec<Expr>,
    pub values: Vec<ExprWithAlias>,
    pub alias: Option<TableAlias>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Unpivot {
    pub table: TableFactor,
    pub include_nulls: Option<bool>,
    pub value: Expr,
    pub name: Ident,
    pub columns: Vec<ExprWithAlias>,
    pub alias: Option<TableAlias>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct JsonTable {
    pub json_expr: Expr,
    pub json_path: Value,
    pub columns: Vec<JsonTableColumn>,
    pub alias: Option<TableAlias>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum JsonTableColumn {
    Named(JsonTableNamedColumn),
    ForOrdinality(Ident),
    Nested {
        path: Value,
        columns: Vec<JsonTableColumn>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct JsonTableNamedColumn {
    pub name: Ident,
    pub data_type: DataType,
    pub path: Value,
    pub exists: bool,
    pub on_empty: Option<JsonFallback>,
    pub on_error: Option<JsonFallback>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct XmlTable {
    pub row_expression: Expr,
    pub passing: Vec<ExprWithAlias>,
    pub columns: Vec<XmlTableColumn>,
    pub alias: Option<TableAlias>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct XmlTableColumn {
    pub name: Ident,
    /// `None` for `FOR ORDINALITY`.
    pub data_type: Option<DataType>,
    pub path: Option<Expr>,
    pub default: Option<Expr>,
}

/// A declared or cast type. Which spellings mean what, and which are refused,
/// is each vendor's; the tree keeps what was written.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DataType {
    /// `BOOL` and `BOOLEAN`
    Boolean,
    TinyInt(Width),
    SmallInt(Width),
    MediumInt(Width),
    Int(Width),
    BigInt(Width),
    /// `SIGNED [INTEGER]` and `UNSIGNED [INTEGER]` of a cast.
    Whole {
        unsigned: bool,
    },
    /// `DECIMAL`, `DEC` and `NUMERIC`
    Decimal(Precision),
    Float(Precision),
    Real {
        unsigned: bool,
    },
    Double(Precision),
    /// `NUMBER`, with `*` for its precision when starred.
    Number {
        star: bool,
        precision: Option<u64>,
        scale: Option<i64>,
    },
    BinaryFloat,
    BinaryDouble,
    Char(Length),
    Varchar(Length),
    Nchar(Length),
    /// `NVARCHAR` and `NVARCHAR2`
    Nvarchar(Length),
    Clob,
    Nclob,
    Long,
    LongRaw,
    Raw(Option<u64>),
    RowId {
        universal: bool,
    },
    Text(BlobSize),
    Blob(BlobSize),
    Binary(Option<u64>),
    Varbinary(Option<u64>),
    Bit(Option<u64>),
    Date,
    Datetime(Option<u64>),
    Time(Option<u64>),
    Timestamp {
        precision: Option<u64>,
        zone: TimeZone,
    },
    IntervalYearToMonth {
        precision: Option<u64>,
    },
    IntervalDayToSecond {
        day: Option<u64>,
        fraction: Option<u64>,
    },
    Json,
    Uuid,
    Year(Option<u64>),
    Enum(Vec<SmolStr>),
    Set(Vec<SmolStr>),
    /// `CHAR(n) CHARACTER SET name` of a MySQL cast.
    CharIn {
        length: Option<u64>,
        charset: SmolStr,
    },
    /// Any other name with its arguments.
    Custom(Box<(ObjectName, Vec<SmolStr>)>),
}

/// The display width of an integer type and whether it is `UNSIGNED`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Width {
    pub digits: Option<u64>,
    pub unsigned: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Precision {
    pub precision: Option<u64>,
    pub scale: Option<i64>,
    pub unsigned: bool,
}

/// A character length with its unit, when written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Length {
    pub length: Option<u64>,
    pub unit: Option<LengthUnit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LengthUnit {
    Char,
    Byte,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlobSize {
    Tiny,
    Regular,
    Medium,
    Long,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TimeZone {
    #[default]
    None,
    With,
    WithLocal,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Statement {
    Query(Box<Query>),
    Insert(Box<Insert>),
    Update(Box<Update>),
    Delete(Box<Delete>),
    Merge(Box<Merge>),
    CreateTable(Box<CreateTable>),
    CreateView(Box<CreateView>),
    CreateIndex(Box<CreateIndex>),
    CreateSequence(Box<CreateSequence>),
    /// `CREATE DATABASE` and `CREATE SCHEMA`
    CreateDatabase {
        name: ObjectName,
        if_not_exists: bool,
    },
    AlterTable(Box<AlterTable>),
    Drop(Box<Drop>),
    RenameTable(Vec<RenameTable>),
    Truncate {
        name: ObjectName,
        partitions: Option<Vec<Ident>>,
    },
    Analyze(Option<ObjectName>),
    Explain(Box<Explain>),
    /// `DESCRIBE name`
    ExplainTable(ObjectName),
    Show(Box<Show>),
    Use(ObjectName),
    LockTables(Vec<LockTable>),
    UnlockTables,
    /// `SET [SESSION|GLOBAL] name = value, ...`
    SetVariables(Vec<SetVariable>),
    SetTransaction(Vec<TransactionMode>),
    StartTransaction(Vec<TransactionMode>),
    Commit {
        chain: bool,
    },
    Rollback {
        chain: bool,
        savepoint: Option<Ident>,
    },
    Savepoint(Ident),
    ReleaseSavepoint(Ident),
    /// Nothing the tree describes: a frontend keeps what it read beside it.
    Extension,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Explain {
    pub analyze: bool,
    pub verbose: bool,
    /// The word of `FORMAT [=] word`, in upper case.
    pub format: Option<SmolStr>,
    pub statement: Statement,
    /// The text of `statement`.
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Insert {
    pub ignore: bool,
    /// `REPLACE INTO`
    pub replace_into: bool,
    pub table: ObjectName,
    pub table_alias: Option<Ident>,
    /// `PARTITION (p, ...)`
    pub partitions: Vec<Ident>,
    pub columns: Vec<ObjectName>,
    /// `None` for `DEFAULT VALUES`.
    pub source: Option<Box<Query>>,
    /// `VALUES (...) AS row(columns)`
    pub insert_alias: Option<TableAlias>,
    /// `ON DUPLICATE KEY UPDATE`
    pub on_duplicate: Option<Vec<Assignment>>,
    pub returning: Option<Vec<SelectItem>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Assignment {
    pub target: AssignmentTarget,
    pub value: Expr,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AssignmentTarget {
    ColumnName(ObjectName),
    Tuple(Vec<ObjectName>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Update {
    pub ignore: bool,
    /// More than one only for MySQL's `UPDATE a, b SET`.
    pub tables: Vec<TableWithJoins>,
    pub assignments: Vec<Assignment>,
    pub from: Vec<TableWithJoins>,
    pub selection: Option<Expr>,
    pub returning: Option<Vec<SelectItem>>,
    pub order_by: Vec<OrderByExpr>,
    pub limit: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Delete {
    /// The targets of `DELETE a, b FROM ...`.
    pub tables: Vec<ObjectName>,
    pub from: Vec<TableWithJoins>,
    pub using: Option<Vec<TableWithJoins>>,
    pub selection: Option<Expr>,
    pub returning: Option<Vec<SelectItem>>,
    pub order_by: Vec<OrderByExpr>,
    pub limit: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Merge {
    pub table: TableFactor,
    pub source: TableFactor,
    pub on: Expr,
    pub clauses: Vec<MergeClause>,
    pub returning: Option<Vec<SelectItem>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MergeClause {
    pub clause_kind: MergeClauseKind,
    pub predicate: Option<Expr>,
    pub action: MergeAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MergeClauseKind {
    Matched,
    NotMatched,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MergeAction {
    Insert(MergeInsertExpr),
    Update(MergeUpdateExpr),
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MergeInsertExpr {
    pub columns: Vec<ObjectName>,
    pub values: Vec<Expr>,
    pub insert_predicate: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MergeUpdateExpr {
    pub assignments: Vec<Assignment>,
    pub update_predicate: Option<Expr>,
    pub delete_predicate: Option<Expr>,
}

/// An expression a definition stores, with its text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Stored {
    pub expr: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CreateTable {
    pub name: ObjectName,
    pub if_not_exists: bool,
    pub temporary: Option<Temporary>,
    pub columns: Vec<ColumnDef>,
    pub constraints: Vec<TableConstraint>,
    pub options: Vec<TableOption>,
    pub query: Option<Box<Query>>,
    pub like: Option<ObjectName>,
    /// `ENABLE ROW MOVEMENT`
    pub row_movement: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Temporary {
    /// `TEMPORARY`
    Session,
    /// `GLOBAL TEMPORARY` with its `ON COMMIT` action.
    Global(OnCommit),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OnCommit {
    Unspecified,
    DeleteRows,
    PreserveRows,
}

/// `name [=] value` after a table or view definition, the name in upper case.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TableOption {
    pub name: SmolStr,
    pub value: SmolStr,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ColumnDef {
    pub name: Ident,
    /// `None` when the definition names no type.
    pub data_type: Option<DataType>,
    pub options: Vec<ColumnOptionDef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ColumnOptionDef {
    /// `CONSTRAINT name`
    pub name: Option<Ident>,
    pub option: ColumnOption,
    pub state: ConstraintAttributes,
}

/// What follows a constraint about when and whether it is checked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ConstraintAttributes {
    pub deferrable: Option<bool>,
    pub initially_deferred: Option<bool>,
    /// MySQL `[NOT] ENFORCED`
    pub enforced: Option<bool>,
    /// Oracle `ENABLE|DISABLE`
    pub enabled: Option<bool>,
    /// Oracle `VALIDATE|NOVALIDATE`
    pub validated: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ColumnOption {
    Null,
    NotNull,
    Default {
        value: Stored,
        /// `DEFAULT ON NULL`
        on_null: bool,
    },
    /// `[GENERATED ALWAYS] AS (expr) [VIRTUAL|STORED]`
    Generated {
        expr: Stored,
        stored: bool,
    },
    /// `GENERATED ... AS IDENTITY`
    Identity {
        generated: IdentityGenerated,
        options: Vec<SequenceOption>,
    },
    AutoIncrement,
    PrimaryKey,
    Unique,
    Check(Stored),
    ForeignKey(Box<References>),
    CharacterSet(Ident),
    Collation(Ident),
    Comment(SmolStr),
    OnUpdate(Expr),
    Invisible,
    Visible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdentityGenerated {
    Always,
    ByDefault,
    ByDefaultOnNull,
}

/// `REFERENCES parent [(columns)] ...`
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct References {
    pub table: ObjectName,
    pub columns: Vec<Ident>,
    pub on_delete: Option<ReferentialAction>,
    pub on_update: Option<ReferentialAction>,
    /// `MATCH FULL|PARTIAL|SIMPLE`
    pub matching: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReferentialAction {
    Restrict,
    Cascade,
    SetNull,
    NoAction,
    SetDefault,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TableConstraint {
    /// `CONSTRAINT name`
    pub name: Option<Ident>,
    pub kind: ConstraintKind,
    pub state: ConstraintAttributes,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ConstraintKind {
    PrimaryKey(KeyParts),
    Unique(KeyParts),
    /// `INDEX` and `KEY`
    Index(KeyParts),
    Fulltext(KeyParts),
    Spatial(KeyParts),
    Check(Stored),
    ForeignKey {
        index_name: Option<Ident>,
        columns: Vec<Ident>,
        references: Box<References>,
    },
}

/// The name, columns and options of a key declared in a table.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyParts {
    pub index_name: Option<Ident>,
    pub columns: Vec<IndexColumn>,
    pub options: IndexOptions,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct IndexOptions {
    /// `USING HASH`
    pub hash: bool,
    pub comment: Option<SmolStr>,
    pub invisible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IndexColumn {
    /// `column`, `column(prefix)` as a call, or an expression.
    pub key: Stored,
    pub options: OrderByOptions,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SequenceOption {
    IncrementBy(Expr),
    MinValue(Option<Expr>),
    MaxValue(Option<Expr>),
    StartWith(Expr),
    Cache(Option<Expr>),
    Cycle(bool),
    Order(bool),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CreateSequence {
    pub name: ObjectName,
    pub if_not_exists: bool,
    pub options: Vec<SequenceOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CreateIndex {
    pub name: Option<ObjectName>,
    pub kind: CreateIndexKind,
    pub if_not_exists: bool,
    pub table_name: ObjectName,
    pub columns: Vec<IndexColumn>,
    pub options: IndexOptions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CreateIndexKind {
    Plain,
    Unique,
    Fulltext,
    Spatial,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CreateView {
    pub or_replace: bool,
    pub materialized: bool,
    pub if_not_exists: bool,
    pub name: ObjectName,
    pub columns: Vec<Ident>,
    pub query: Box<Query>,
    /// The text of `query`.
    pub query_span: Span,
    pub params: Option<ViewParams>,
    pub check_option: Option<CheckOption>,
}

/// `ALGORITHM`, `DEFINER` and `SQL SECURITY` of a MySQL view.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ViewParams {
    pub algorithm: Option<ViewAlgorithm>,
    pub definer: Option<Account>,
    /// Whether `SQL SECURITY INVOKER` was written, not `DEFINER`.
    pub invoker: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewAlgorithm {
    Undefined,
    Merge,
    TempTable,
}

/// `user[@host]`, or `CURRENT_USER`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Account {
    pub user: Ident,
    pub host: Option<Ident>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckOption {
    Cascaded,
    Local,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AlterTable {
    pub name: ObjectName,
    pub if_exists: bool,
    pub operations: Vec<AlterTableOperation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AlterTableOperation {
    AddColumn {
        column: ColumnDef,
        if_not_exists: bool,
        position: Option<ColumnPosition>,
    },
    AddConstraint(TableConstraint),
    /// `MODIFY`: the type may be missing in Oracle.
    ModifyColumn {
        column: ColumnDef,
        position: Option<ColumnPosition>,
    },
    ChangeColumn {
        old_name: Ident,
        column: ColumnDef,
        position: Option<ColumnPosition>,
    },
    AlterColumn {
        name: Ident,
        change: AlterColumn,
    },
    DropColumns {
        names: Vec<Ident>,
        if_exists: bool,
        cascade: bool,
        /// Oracle `SET UNUSED`
        unused: bool,
    },
    DropConstraint {
        name: Ident,
        if_exists: bool,
        cascade: bool,
    },
    DropPrimaryKey {
        cascade: bool,
    },
    DropForeignKey(Ident),
    DropIndex(Ident),
    DropPartitions(Vec<Ident>),
    RenameColumn {
        from: Ident,
        to: Ident,
    },
    RenameTable(ObjectName),
    /// Oracle `ENABLE|DISABLE [VALIDATE|NOVALIDATE] CONSTRAINT name`
    SetConstraintState {
        name: Ident,
        state: ConstraintState,
    },
    ValidateConstraint(Ident),
    Option(TableOption),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ColumnPosition {
    First,
    After(Ident),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AlterColumn {
    SetDefault(Stored),
    DropDefault,
    SetNotNull,
    DropNotNull,
    SetDataType(DataType),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RenameTable {
    pub old_name: ObjectName,
    pub new_name: ObjectName,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Drop {
    pub object_type: ObjectType,
    pub temporary: bool,
    pub if_exists: bool,
    pub names: Vec<ObjectName>,
    pub cascade: bool,
    /// `DROP INDEX name ON table`
    pub table: Option<ObjectName>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObjectType {
    Table,
    View,
    MaterializedView,
    Index,
    Sequence,
    Database,
    User,
    Role,
}

impl ObjectType {
    pub fn text(self) -> &'static str {
        match self {
            Self::Table => "TABLE",
            Self::View => "VIEW",
            Self::MaterializedView => "MATERIALIZED VIEW",
            Self::Index => "INDEX",
            Self::Sequence => "SEQUENCE",
            Self::Database => "DATABASE",
            Self::User => "USER",
            Self::Role => "ROLE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Show {
    pub kind: ShowKind,
    pub full: bool,
    pub extended: bool,
    pub global: bool,
    /// The table of `SHOW COLUMNS`, the object of `SHOW CREATE`.
    pub object: Option<ObjectName>,
    /// `FROM schema`
    pub schema: Option<ObjectName>,
    pub filter: Option<ShowFilter>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShowKind {
    Tables,
    Columns,
    Databases,
    Status,
    Variables,
    Collation,
    Charset,
    CreateTable,
    CreateView,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ShowFilter {
    Like(SmolStr),
    Where(Expr),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LockTable {
    pub table: ObjectName,
    pub alias: Option<Ident>,
    pub write: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SetVariable {
    pub scope: Option<VariableScope>,
    pub name: ObjectName,
    pub value: Expr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VariableScope {
    Global,
    Session,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransactionMode {
    ReadOnly,
    ReadWrite,
    ReadUncommitted,
    ReadCommitted,
    RepeatableRead,
    Serializable,
}

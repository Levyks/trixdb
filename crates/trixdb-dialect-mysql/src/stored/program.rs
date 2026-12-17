//! The compiled form of stored code: scopes resolved to slots, every SQL
//! statement and expression parsed once, jumps bound to their block.

use std::sync::Arc;

use trixdb_catalog::ColumnDef;
use trixdb_compiler_port::Statement;
use trixdb_core::Value;

/// A place a statement of the body reads a value from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// A parameter or local variable.
    Local(usize),
    /// `OLD.column` or `NEW.column`, by upper-cased column name.
    Old(String),
    New(String),
    /// A placeholder of the statement the client sent.
    Bind(usize),
}

/// A place a value is stored to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Local(usize),
    New(String),
    /// `@name`, without the sign.
    User(String),
    /// `[@@][scope.]name` as written.
    System(String),
    Bind(usize),
}

/// A statement or expression with the variables it reads in slot order.
#[derive(Debug, Clone)]
pub struct Sql {
    pub statement: Arc<Statement>,
    pub reads: Vec<Read>,
}

/// An expression of the body. The two forms that need no query are kept apart
/// because loops consist of them.
#[derive(Debug, Clone)]
pub enum Expr {
    Literal(Value),
    Read(Read),
    /// A query of one row and one column.
    Query(Sql),
}

/// A parameter or local variable: its type and its name in messages.
pub type Local = ColumnDef;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    In,
    Out,
    InOut,
}

#[derive(Debug, Clone)]
pub struct Parameter {
    pub mode: Mode,
    pub slot: usize,
}

/// What a handler or condition names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConditionValue {
    Code(u16),
    State(String),
    Warning,
    NotFound,
    Exception,
}

#[derive(Debug)]
pub struct Handler {
    pub exits: bool,
    pub conditions: Vec<ConditionValue>,
    pub body: Vec<Stmt>,
}

#[derive(Debug)]
pub struct Block {
    pub id: usize,
    /// The locals declared here with their default.
    pub locals: Vec<(usize, Option<Expr>)>,
    pub cursors: Vec<usize>,
    pub handlers: Vec<Handler>,
    pub body: Vec<Stmt>,
}

#[derive(Debug, Clone)]
pub struct Signal {
    /// `None` for a `RESIGNAL` without a condition.
    pub condition: Option<ConditionValue>,
    pub items: Vec<(&'static str, Expr)>,
}

/// One item `GET DIAGNOSTICS` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementItem {
    Number,
    RowCount,
}

#[derive(Debug)]
pub enum Diagnostics {
    Statement(Vec<(Target, StatementItem)>),
    Condition {
        number: Expr,
        items: Vec<(Target, &'static str)>,
    },
}

#[derive(Debug)]
pub struct Call {
    /// `[schema.]name` as written.
    pub name: Vec<String>,
    /// Each argument with the place an `OUT` parameter writes back to.
    pub arguments: Vec<(Expr, Option<Target>)>,
}

/// Where the text of a dynamic statement comes from.
#[derive(Debug, Clone)]
pub enum DynamicText {
    Literal(String),
    User(String),
}

#[derive(Debug)]
pub enum Stmt {
    Block(Block),
    Sql(Sql),
    /// A query whose one row goes to variables.
    SelectInto {
        query: Sql,
        targets: Vec<Target>,
    },
    Set(Vec<(Target, Expr)>),
    If {
        arms: Vec<(Expr, Vec<Stmt>)>,
        otherwise: Vec<Stmt>,
    },
    Case {
        /// The operand, kept in a slot of its own so it is evaluated once.
        operand: Option<(usize, Expr)>,
        arms: Vec<(Expr, Vec<Stmt>)>,
        /// `None` raises when no arm matches.
        otherwise: Option<Vec<Stmt>>,
    },
    Loop {
        id: usize,
        body: Vec<Stmt>,
    },
    While {
        id: usize,
        condition: Expr,
        body: Vec<Stmt>,
    },
    Repeat {
        id: usize,
        body: Vec<Stmt>,
        until: Expr,
    },
    Leave(usize),
    Iterate(usize),
    Return(Expr),
    Open(usize),
    Fetch {
        cursor: usize,
        targets: Vec<usize>,
    },
    Close(usize),
    Call(Call),
    Signal(Signal),
    Resignal(Signal),
    GetDiagnostics {
        stacked: bool,
        what: Diagnostics,
    },
    Prepare {
        name: String,
        text: DynamicText,
    },
    Execute {
        name: String,
        using: Vec<String>,
    },
    Deallocate(String),
}

/// A routine, trigger or event body, or one statement the client sent that
/// this language runs.
#[derive(Debug)]
pub struct Program {
    pub parameters: Vec<Parameter>,
    pub returns: Option<Local>,
    /// Every local of the program by slot; `None` for one without a type.
    pub locals: Vec<Option<Local>>,
    pub cursors: Vec<(String, Sql)>,
    /// The `NEW` (true) and `OLD` columns a trigger names, upper-cased.
    pub row_columns: Vec<(bool, String)>,
    pub body: Vec<Stmt>,
}

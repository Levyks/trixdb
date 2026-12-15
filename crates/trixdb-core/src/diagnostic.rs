//! Semantic error taxonomy and vendor-independent diagnostics (G09).
//!
//! Shared engine components emit [`Fault`] carrying a structured [`Condition`].
//! Each SQL frontend (`trixdb-dialect-oracle`, `trixdb-dialect-mysql`) renders
//! a [`Fault`] into its own [`Diagnostic`] with vendor code, SQLSTATE, and
//! wording. No vendor-to-vendor error translation exists in the kernel.

use serde::{Deserialize, Serialize};

/// Stable opaque object identifier for diagnostics before name enrichment.
pub type ObjectId = u64;
/// Stable column identifier.
pub type ColumnId = u32;
/// Stable domain identifier.
pub type DomainId = u32;

/// Source byte span in original SQL text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

/// Execution phase where a fault occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Phase {
    Parse,
    Bind,
    Authorize,
    Plan,
    Execute,
    Fetch,
    Commit,
    Rollback,
    Recovery,
}

/// Integrity constraint violation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Violation {
    Unique,
    PrimaryKey,
    NotNull,
    Check,
    ForeignKeyMissingParent,
    ForeignKeyReferencedParent,
}

/// Length measurement unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LengthUnit {
    Bytes,
    Chars,
}

/// Reason a lock acquisition failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LockReason {
    Nowait,
    Timeout,
    Deadlock,
}

/// Reason a prepared statement or cursor became stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StaleReason {
    SchemaChanged,
    BindLayoutChanged,
    DescriptorChanged,
    SessionReset,
}

/// Resource limit exceeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Resource {
    MemoryBudget,
    TriggerDepth,
    StatementTimeout,
    RowLimit,
    ExpressionDepth,
}

/// Token identifying an in-doubt commit whose durable outcome is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CommitToken(pub u64);

/// Structured semantic condition emitted by shared engine layers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Condition {
    Constraint {
        kind: Violation,
        object: ObjectId,
        object_name: Option<String>,
        column: Option<ColumnId>,
        column_name: Option<String>,
    },
    Range {
        domain: DomainId,
        column: Option<ColumnId>,
        detail: String,
    },
    InvalidConversion {
        from: String,
        to: String,
        detail: String,
    },
    Length {
        actual: u64,
        limit: u64,
        unit: LengthUnit,
        column: Option<String>,
    },
    DivisionByZero,
    NumericOverflow {
        detail: String,
    },
    ObjectNotFound {
        kind: String,
        name: String,
    },
    ObjectAlreadyExists {
        kind: String,
        name: String,
    },
    InsufficientPrivileges {
        action: String,
    },
    ReadOnlySession,
    ReadOnlyTransaction,
    LockConflict(LockReason),
    StaleStatement(StaleReason),
    WrongEngine,
    Cancelled,
    ResourceLimit(Resource),
    CommitUnknown(CommitToken),
    Syntax {
        detail: String,
    },
    Internal {
        detail: String,
    },
}

/// A semantic fault with execution phase, optional source span, and zero-based
/// batch row offset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fault {
    pub condition: Condition,
    pub phase: Phase,
    pub span: Option<Span>,
    /// Zero-based batch row offset, converted to 1-based only at vendor rendering.
    pub row: Option<u64>,
}

impl Fault {
    pub fn new(condition: Condition, phase: Phase) -> Self {
        Self {
            condition,
            phase,
            span: None,
            row: None,
        }
    }

    pub fn with_span(mut self, span: Span) -> Self {
        self.span = Some(span);
        self
    }

    pub fn with_row(mut self, row: u64) -> Self {
        self.row = Some(row);
        self
    }

    /// Whether the commit outcome is uncertain and must NOT be retried blindly.
    pub fn is_commit_unknown(&self) -> bool {
        matches!(self.condition, Condition::CommitUnknown(_))
    }

    /// Whether this fault is retryable at the statement/transaction level.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self.condition,
            Condition::LockConflict(LockReason::Deadlock | LockReason::Timeout)
                | Condition::StaleStatement(_)
        )
    }
}

/// Target vendor for rendered diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Vendor {
    Oracle,
    MySql,
}

/// 5-character ANSI/MySQL SQLSTATE.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SqlState(pub [u8; 5]);

impl SqlState {
    pub const fn from_bytes(bytes: [u8; 5]) -> Self {
        Self(bytes)
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or("HY000")
    }
}

/// Frontend-rendered diagnostic for wire protocols and embedded callers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub vendor: Vendor,
    pub code: u32,
    pub state: Option<SqlState>,
    pub text: String,
}

/// Severity distinguishing warnings from fatal errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Severity {
    Note,
    Warning,
    Error,
}

/// Non-fatal warning emitted during execution (separate from [`Fault`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    pub severity: Severity,
    pub condition: Condition,
    pub message: String,
}

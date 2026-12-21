//! Shared types and structured errors for TrixDB.

pub mod cancel;
pub mod collation;
mod constraint;
pub mod datetime;
mod dialect;
pub mod domain;
mod error;
mod number;
pub mod numeric;
mod partition;
mod password;
pub mod sql_mode;
pub mod sqltext;
pub mod stage;
pub mod txn_state;
mod types;
pub mod uuid_v7;

pub use collation::{CharsetId, CollationId};
pub use constraint::ConstraintState;
pub use dialect::{Dialect, Language, Release, UniqueNulls};
pub use domain::{
    CoercionPlan, Comparison, ComparisonDomain, Domain, DomainProvenance, OwnedBind,
    probe_domain_key,
};
pub use error::{
    ConstraintAction, DatetimeFault, DbError, DefinitionFrame, DevelopmentRefusal, Diagnostic,
    EvaluatorFault, Fault, FaultContext, ForeignKeyRef, FunctionFault, IdentityFault, LengthUnit,
    MAX_DEFINITION_FRAMES, NamedWindowFault, NotNullColumn, ObjectKind, Phase, RaisedCondition,
    RangeDomain, ReferencedTarget, Retry, Rule, SequenceFault, Span, StaleReason, TemporalFault,
    UniqueKey, VariableFault, Vendor, WindowFrameFault, WriteKind, definition_suffix,
};
pub use partition::{
    IntervalUnit, PartitionBoundValue, PartitionBounds, PartitionHashing, PartitionId,
    PartitionKeyComponent, PartitionKeyFunction, PartitionMeta, PartitionMethod,
    PartitionNullOrder, PartitionSpec,
};
pub use password::Password;
pub use sql_mode::SqlModes;
pub use txn_state::{
    ActiveCut, EventKind, IsolationLevel, Scope, ScopeId, StateKind, TransitionEffect,
    TransitionRow, TxnEvent, TxnState, transition_table,
};
pub use types::{
    ColumnMeta, DEFAULT_TIMESTAMP_PRECISION, DataType, GeometryShape, Row, TextKind, TextType,
    Value, assign_values,
};

pub use number::{MAX_DIGITS, MAX_PRECISION, Number, NumberError, RoundingStrategy, Wide};
/// The exact decimal carried by `Value::Decimal`.
pub type Decimal = Number;

pub use uuid::Uuid;

//! Shared types and structured errors for TrixDB.

pub mod cancel;
mod constraint;
pub mod datetime;
mod dialect;
pub mod domain;
mod error;
mod number;
mod password;
pub mod numeric;
mod partition;
pub mod sqltext;
pub mod stage;
pub mod txn_state;
mod types;

pub use constraint::ConstraintState;
pub use dialect::{Dialect, UniqueNulls};
pub use domain::{
    probe_domain_key,
    CoercionPlan, CollationId, Comparison, ComparisonDomain, Domain, DomainProvenance, OwnedBind,
};
pub use error::{
    definition_suffix, ConstraintAction, DbError, DefinitionFrame, DevelopmentRefusal, Diagnostic, Fault, FaultContext, ForeignKeyRef, FunctionFault, IdentityFault, LengthUnit, MAX_DEFINITION_FRAMES, NotNullColumn, ObjectKind,
    Phase, RangeDomain, ReferencedTarget, Retry, Rule, SequenceFault,
    Span, StaleReason, TemporalFault, UniqueKey, Vendor, WriteKind,
};
pub use partition::{IntervalUnit, PartitionId, PartitionMeta, PartitionSpec};
pub use password::Password;
pub use types::{ColumnMeta, DEFAULT_TIMESTAMP_PRECISION, DataType, Row, Value};
pub use txn_state::{
    ActiveCut, EventKind, IsolationLevel, Scope, ScopeId, StateKind, TransitionEffect,
    TransitionRow, TxnEvent, TxnState, transition_table,
};

pub use number::{MAX_DIGITS, Number, NumberError, RoundingStrategy};
/// The exact decimal carried by `Value::Decimal`.
pub type Decimal = Number;

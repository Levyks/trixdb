//! Shared types and structured errors for TrixDB.

mod error;
mod number;
mod partition;
mod types;

pub use error::{
    ConstraintAction, DbError, Diagnostic, Fault, FaultContext, ForeignKeyRef, LengthUnit, NotNullColumn, ObjectKind,
    Phase, RangeDomain, ReferencedTarget, Retry, Rule, SequenceFault,
    Span, StaleReason, TemporalFault, UniqueKey, Vendor, WriteKind,
};
pub use partition::{IntervalUnit, PartitionId, PartitionMeta, PartitionSpec};
pub use types::{ColumnMeta, DEFAULT_TIMESTAMP_PRECISION, DataType, Row, Value};

pub use number::{MAX_DIGITS, Number, NumberError, RoundingStrategy};
/// The exact decimal carried by `Value::Decimal`.
pub type Decimal = Number;

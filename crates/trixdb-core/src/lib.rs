//! Shared types and structured errors for TrixDB.

pub mod codes;
pub mod diagnostic;
pub mod domain;
mod error;
mod number;
mod partition;
mod types;

pub use error::DbError;
pub use partition::{IntervalUnit, PartitionId, PartitionMeta, PartitionSpec};
pub use types::{ColumnMeta, DEFAULT_TIMESTAMP_PRECISION, DataType, Row, Value};

pub use number::{MAX_DIGITS, Number, NumberError, RoundingStrategy};
/// The exact decimal carried by `Value::Decimal`.
pub type Decimal = Number;

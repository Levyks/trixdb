//! Shared types and structured errors for TrixDB.

pub mod codes;
pub mod cancel;
pub mod datetime;
mod dialect;
mod error;
mod number;
pub mod numeric;
mod partition;
pub mod sqltext;
mod types;

pub use dialect::Dialect;
pub use error::DbError;
pub use partition::{IntervalUnit, PartitionId, PartitionMeta, PartitionSpec};
pub use types::{ColumnMeta, DEFAULT_TIMESTAMP_PRECISION, DataType, Row, Value};

pub use number::{MAX_DIGITS, Number, NumberError, RoundingStrategy};
/// The exact decimal carried by `Value::Decimal`.
pub type Decimal = Number;

//! Shared types and structured errors for TrixDB.

mod error;
mod partition;
mod types;

pub use error::DbError;
pub use partition::{IntervalUnit, PartitionId, PartitionMeta, PartitionSpec};
pub use types::{ColumnMeta, DataType, Row, Value};

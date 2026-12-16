//! Parser-free host cursor contract shared by stored-language execution and the
//! engine-owned cursor implementation.

use std::any::Any;

use trixdb_core::{ColumnMeta, DbError, Row};

/// The result set behind a stored-code `REF CURSOR`, supplied by the host.
pub trait HostCursor: Any {
    fn schema(&self) -> &[ColumnMeta];
    fn next_row(&mut self) -> Result<Option<Row>, DbError>;
    fn into_any(self: Box<Self>) -> Box<dyn Any>;
}

//! Table row access paths, partition routing, encoding, and secondary-index access.
//! Core key encoding, projected row decoding, partition bounds, and mutation
//! primitives have been extracted to `trixdb-rowstore` (T10).

mod scan;

pub use scan::*;
pub use trixdb_rowstore::encode::*;
pub use trixdb_rowstore::mutate::*;

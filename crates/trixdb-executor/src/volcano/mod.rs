//! Production volcano operators, monomorphized over the IR's bound expression;
//! `trixdb-sql` builds every generic query through `build_query_executor`.

mod bound;
mod expr;
mod keys;
mod runtime;

pub mod agg;
pub mod connect_by;
pub mod join;
pub mod semi;
pub mod window;

pub use agg::HashAggregateExec;
pub use connect_by::ConnectByExec;
pub use expr::{InlAccess, RowProbe, UniqueLookup, VolcanoExpr, VolcanoShape};
pub use join::*;
pub use keys::KeyTable;
pub use runtime::*;
pub use semi::{OuterIndex, SemiJoinExec};
pub use window::WindowExec;

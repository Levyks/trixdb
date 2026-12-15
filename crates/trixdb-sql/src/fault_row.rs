//! The row at which a multi-row statement failed.
//!
//! DML loops know which row of an INSERT or UPDATE raised an error, but the
//! error value itself is only the condition. The loop notes its zero-based row
//! here (a per-thread slot, because a statement executes synchronously on one
//! thread); a caller that renders MySQL text ("... at row N") reads it with
//! [`take_row`] on the same thread right after the statement fails, and calls
//! [`clear_row`] before running the next statement.

use std::cell::Cell;

thread_local! {
    static ROW: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Record the zero-based row being processed.
pub(crate) fn note(row: usize) {
    ROW.with(|slot| slot.set(Some(row as u64)));
}

/// Forget the noted row (the loop finished or a new statement starts).
pub fn clear_row() {
    ROW.with(|slot| slot.set(None));
}

/// The zero-based row noted by the statement that just failed on this thread.
pub fn take_row() -> Option<u64> {
    ROW.with(Cell::take)
}

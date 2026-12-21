//! MySQL bind numbering: `?` is the only placeholder and every occurrence
//! takes the next slot.

use crate::frontend::bind::{BindLabel, SlotAllocator};
use trixdb_core::DbError;

pub fn number(labels: &[BindLabel]) -> Result<Vec<u32>, DbError> {
    let mut slots = SlotAllocator::default();
    labels.iter().map(|_| slots.take_free()).collect()
}

//! MySQL bind numbering: `?` is the only placeholder and every occurrence
//! takes the next slot.

use trixdb_core::DbError;
use trixdb_frontend_support::bind::{BindRules, RawLabel, SlotAllocator};

/// The placeholders MySQL statements spell. `:name` and `$name` are left to
/// the grammar, which refuses them.
pub const RULES: BindRules = BindRules {
    colon: false,
    dollar: false,
    number,
};

fn number(labels: &[RawLabel]) -> Result<Vec<u32>, DbError> {
    let mut slots = SlotAllocator::default();
    labels.iter().map(|_| slots.take_free()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlparser::dialect::MySqlDialect;
    use trixdb_frontend_support::bind::scan_statement;

    #[test]
    fn only_question_marks_are_placeholders() {
        let scanned = scan_statement("SELECT ?, :a, ?", &MySqlDialect {}, &RULES).unwrap();
        let slots: Vec<u32> = scanned.layout.occurrences.iter().map(|o| o.slot).collect();
        assert_eq!(slots, [0, 1]);
    }
}
